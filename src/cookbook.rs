//! Saved recipes: one readable JSON file, plus a folder of photos.

use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::recipe::Recipe;

pub const CANNOT_WRITE: &str = "The recipe folder can’t be written to, so nothing was changed. Check the folder’s permissions and free space.";

const INCOMPLETE: &str = "A recipe needs a title and at least one ingredient or step.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    /// Never reused, so an old link can't open a different recipe.
    pub id: u64,
    #[serde(flatten)]
    pub recipe: Recipe,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Book {
    next_id: u64,
    recipes: Vec<Saved>,
}

/// A file to import. The cookbook file itself fits this too.
#[derive(Deserialize)]
struct Import {
    recipes: Vec<Recipe>,
}

#[derive(Debug, PartialEq)]
pub struct Imported {
    pub added: usize,
    pub already_saved: usize,
    pub unusable: usize,
}

pub struct Cookbook {
    folder: PathBuf,
    book: Mutex<Book>,
}

impl Cookbook {
    /// Opens the cookbook, or says in plain words why saving can't work.
    ///
    /// With `must_be_mapped`, a folder that lives inside the container is
    /// refused, because an update would silently delete everything in it.
    pub fn open(folder: &Path, must_be_mapped: bool) -> Result<Self, String> {
        if must_be_mapped && !is_mapped(folder) {
            return Err(format!(
                "To save recipes, add a path to this container with container path {} and a host folder such as /mnt/user/appdata/justtherecipe. Without it, saved recipes would be lost at the next update.",
                folder.display()
            ));
        }
        let cannot_write = |_| {
            format!(
                "The folder mapped to {} can’t be written to. Check its permissions.",
                folder.display()
            )
        };
        fs::create_dir_all(folder.join("photos")).map_err(cannot_write)?;
        let probe = folder.join(".write-test");
        fs::write(&probe, "").map_err(cannot_write)?;
        let _ = fs::remove_file(probe);

        let file = folder.join("cookbook.json");
        // A damaged file is reported and left alone, never overwritten.
        let book = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                format!("The saved recipes in cookbook.json can’t be read ({error}). The file was left as it is.")
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Book {
                next_id: 1,
                recipes: Vec::new(),
            },
            Err(error) => return Err(format!("cookbook.json can’t be opened ({error}).")),
        };
        Ok(Self {
            folder: folder.to_owned(),
            book: Mutex::new(book),
        })
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
    }

    /// Applies a change only once it is safely on disk.
    fn change<T>(&self, edit: impl FnOnce(&mut Book) -> T) -> Result<T, String> {
        let mut current = self.book();
        let mut next = current.clone();
        let result = edit(&mut next);
        self.write(&next).map_err(|error| {
            eprintln!("Could not write cookbook.json: {error}");
            CANNOT_WRITE.to_owned()
        })?;
        *current = next;
        Ok(result)
    }

    fn write(&self, book: &Book) -> io::Result<()> {
        write_whole(
            &self.folder.join("cookbook.json"),
            &serde_json::to_vec_pretty(book)?,
        )
    }

    pub fn len(&self) -> usize {
        self.book().recipes.len()
    }

    pub fn get(&self, id: u64) -> Option<Recipe> {
        let book = self.book();
        let saved = book.recipes.iter().find(|saved| saved.id == id)?;
        Some(saved.recipe.clone())
    }

    pub fn saved_from(&self, source: &str) -> Option<u64> {
        let book = self.book();
        let same = |saved: &&Saved| {
            saved.recipe.source_url.as_deref().map(link_key) == Some(link_key(source))
        };
        book.recipes.iter().find(same).map(|saved| saved.id)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The names of all collections, in order, with how many recipes each has.
    pub fn collections(&self) -> Vec<(String, usize)> {
        let mut found: Vec<(String, usize)> = Vec::new();
        for saved in &self.book().recipes {
            for name in &saved.recipe.collections {
                match found.iter_mut().find(|(known, _)| same_name(known, name)) {
                    Some((_, count)) => *count += 1,
                    None => found.push((name.clone(), 1)),
                }
            }
        }
        found.sort_by_cached_key(|(name, _)| name.to_lowercase());
        found
    }

    /// Makes a collection hold exactly these recipes, renaming it from `old`.
    pub fn set_collection(&self, old: &str, name: &str, ids: &[u64]) -> Result<(), String> {
        let name = collection_name(name);
        if name.is_empty() {
            return Err("Give the collection a name.".into());
        }
        let is_taken = self
            .collections()
            .iter()
            .any(|(known, _)| same_name(known, &name));
        if is_taken && !same_name(old, &name) {
            return Err(format!("There is already a collection called {name}."));
        }
        self.change(|book| {
            for saved in &mut book.recipes {
                let collections = &mut saved.recipe.collections;
                collections.retain(|known| !same_name(known, old) && !same_name(known, &name));
                if ids.contains(&saved.id) {
                    collections.push(name.clone());
                }
            }
        })
    }

    /// Recipes with every searched word in the title or ingredients, by title.
    /// With a collection, only the recipes in it.
    pub fn search(&self, words: &str, collection: &str) -> Vec<Saved> {
        let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
        let mut found: Vec<Saved> = self
            .book()
            .recipes
            .iter()
            .filter(|saved| {
                let names = &saved.recipe.collections;
                collection.is_empty() || names.iter().any(|name| same_name(name, collection))
            })
            .filter(|saved| {
                let mut text = saved.recipe.title.to_lowercase();
                for item in saved.recipe.ingredients.iter().flat_map(|s| &s.items) {
                    text.push('\n');
                    text.push_str(&item.to_lowercase());
                }
                words.iter().all(|word| text.contains(word))
            })
            .cloned()
            .collect();
        found.sort_by_cached_key(|saved| saved.recipe.title.to_lowercase());
        found
    }

    /// Saves a recipe, or returns the one already saved from the same page.
    pub fn save(&self, recipe: Recipe) -> Result<u64, String> {
        let recipe = tidy(recipe).ok_or("That recipe is empty, so it was not saved.")?;
        self.change(|book| match find_same(book, &recipe) {
            Some(id) => id,
            None => add(book, recipe),
        })
    }

    /// Adds a recipe typed in by hand.
    pub fn create(&self, recipe: Recipe) -> Result<u64, String> {
        let recipe = tidy(recipe).ok_or(INCOMPLETE)?;
        self.change(|book| add(book, recipe))
    }

    pub fn import(&self, file: &[u8]) -> Result<Imported, String> {
        let file = file.strip_prefix(b"\xef\xbb\xbf").unwrap_or(file);
        let import: Import = serde_json::from_slice(file)
            .map_err(|_| "That file isn’t a recipe export, so nothing was imported.")?;
        self.change(|book| {
            let mut result = Imported {
                added: 0,
                already_saved: 0,
                unusable: 0,
            };
            for recipe in import.recipes {
                match tidy(recipe) {
                    None => result.unusable += 1,
                    Some(recipe) if find_same(book, &recipe).is_some() => result.already_saved += 1,
                    Some(recipe) => {
                        add(book, recipe);
                        result.added += 1;
                    }
                }
            }
            result
        })
    }

    /// Replaces a saved recipe. Its link, photo and address stay the same.
    pub fn update(&self, id: u64, recipe: Recipe) -> Result<(), String> {
        let recipe = tidy(recipe).ok_or(INCOMPLETE)?;
        self.change(|book| {
            let saved = book.recipes.iter_mut().find(|saved| saved.id == id);
            saved.map(|saved| {
                let old = std::mem::replace(&mut saved.recipe, recipe);
                saved.recipe.source_url = old.source_url;
                saved.recipe.image_url = old.image_url;
            })
        })?
        .ok_or_else(|| "That recipe is no longer in the cookbook.".to_owned())
    }

    pub fn remove(&self, id: u64) -> Result<(), String> {
        self.change(|book| book.recipes.retain(|saved| saved.id != id))?;
        let _ = fs::remove_file(self.photo_file(id));
        Ok(())
    }

    /// The whole cookbook, in a form that can be imported again.
    pub fn export(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(&*self.book()).unwrap_or_default()
    }

    fn photo_file(&self, id: u64) -> PathBuf {
        self.folder.join("photos").join(id.to_string())
    }

    pub fn has_photo(&self, id: u64) -> bool {
        self.photo_file(id).exists()
    }

    /// A number that changes when the photo is replaced. `None` without one.
    pub fn photo_version(&self, id: u64) -> Option<u128> {
        let changed = fs::metadata(self.photo_file(id)).ok()?.modified().ok()?;
        let since = changed.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(since.as_millis())
    }

    pub fn photo(&self, id: u64) -> Option<(&'static str, Vec<u8>)> {
        let bytes = fs::read(self.photo_file(id)).ok()?;
        Some((picture_type(&bytes)?, bytes))
    }

    /// Keeps a photo, replacing any old one, if it really is a picture.
    pub fn keep_photo(&self, id: u64, bytes: &[u8]) -> bool {
        // Holding the lock means the recipe can't be removed half-way.
        let book = self.book();
        book.recipes.iter().any(|saved| saved.id == id)
            && picture_type(bytes).is_some()
            && write_whole(&self.photo_file(id), bytes).is_ok()
    }

    /// Recipes that have a photo on their original site but not here yet.
    pub fn missing_photos(&self) -> Vec<(u64, Url)> {
        self.book()
            .recipes
            .iter()
            .filter(|saved| !self.has_photo(saved.id))
            .filter_map(|saved| {
                let link = saved.recipe.image_url.as_deref()?;
                Some((saved.id, Url::parse(link).ok()?))
            })
            .collect()
    }
}

/// Replaces a file in one go, so a power cut can't leave half of it.
pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let unfinished = path.with_extension("tmp");
    let mut file = fs::File::create(&unfinished)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(unfinished, path)
}

fn is_mapped(folder: &Path) -> bool {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    mounts
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .any(|mounted| Path::new(mounted) == folder)
}

fn add(book: &mut Book, recipe: Recipe) -> u64 {
    let id = book.next_id;
    book.next_id += 1;
    book.recipes.push(Saved { id, recipe });
    id
}

/// The same page, or for recipes without a link, the same title.
fn find_same(book: &Book, recipe: &Recipe) -> Option<u64> {
    let same = |saved: &&Saved| match (&saved.recipe.source_url, &recipe.source_url) {
        (Some(a), Some(b)) => link_key(a) == link_key(b),
        (None, None) => saved.recipe.title.eq_ignore_ascii_case(&recipe.title),
        _ => false,
    };
    book.recipes.iter().find(same).map(|saved| saved.id)
}

/// Links that differ only in tracking tags, `www.` and the like are the same.
fn link_key(link: &str) -> String {
    let Ok(url) = Url::parse(link) else {
        return link.to_owned();
    };
    let query: Vec<String> = url
        .query_pairs()
        .filter(|(name, _)| !name.starts_with("utm_") && name != "fbclid" && name != "gclid")
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    format!(
        "{}{}?{}",
        url.host_str()
            .unwrap_or_default()
            .trim_start_matches("www."),
        url.path().trim_end_matches('/'),
        query.join("&"),
    )
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Commas separate collections on the edit page, so names can't have them.
fn collection_name(text: &str) -> String {
    text.replace(',', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Drops empty parts and unsafe links. `None` when no recipe is left.
fn tidy(mut recipe: Recipe) -> Option<Recipe> {
    let trim = |text: Option<String>| {
        text.map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let web_link = |link: Option<String>| {
        trim(link).filter(|link| {
            Url::parse(link).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
        })
    };
    recipe.title = recipe.title.trim().to_owned();
    recipe.source_url = web_link(recipe.source_url);
    recipe.image_url = web_link(recipe.image_url);
    recipe.servings = trim(recipe.servings);
    recipe.total_time = trim(recipe.total_time);
    recipe.notes = trim(recipe.notes);
    for sections in [&mut recipe.ingredients, &mut recipe.steps] {
        for section in sections.iter_mut() {
            section.items.retain(|item| !item.trim().is_empty());
        }
        sections.retain(|section| !section.items.is_empty());
    }
    let mut names: Vec<String> = Vec::new();
    for name in recipe.collections.iter().map(|name| collection_name(name)) {
        if !name.is_empty() && !names.iter().any(|known| same_name(known, &name)) {
            names.push(name);
        }
    }
    recipe.collections = names;
    let has_content = !recipe.ingredients.is_empty() || !recipe.steps.is_empty();
    (has_content && !recipe.title.is_empty()).then_some(recipe)
}

/// Recognises the picture formats browsers show. SVG is left out because it
/// can contain scripts.
pub fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        [
            _,
            _,
            _,
            _,
            b'f',
            b't',
            b'y',
            b'p',
            b'a',
            b'v',
            b'i',
            b'f' | b's',
            ..,
        ] => Some("image/avif"),
        _ => None,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A folder that is deleted when the test ends.
    pub struct TempFolder(pub PathBuf);

    impl TempFolder {
        pub fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("jtr-{}-{name}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const FILE: &str = r#"{"exported_from":"elsewhere","recipes":[
        {"title":"Soup","source_url":"https://www.example.com/soup/?utm_source=x","image_url":null,
         "ingredients":[{"name":null,"items":["2 leeks",""]}],"steps":[{"name":null,"items":["Simmer."]}],
         "notes":"Good cold","other_id":"abc"},
        {"title":"Cheese crackers","source_url":"javascript:alert(1)","ingredients":[{"items":["Crackers"]}]},
        {"title":"Empty"}]}"#;

    #[test]
    fn imports_once_and_survives_a_restart() {
        let folder = TempFolder::new("import");
        let cookbook = Cookbook::open(&folder.0, false).unwrap();
        let counts = |added, already_saved| Imported {
            added,
            already_saved,
            unusable: 1,
        };
        assert_eq!(cookbook.import(FILE.as_bytes()).unwrap(), counts(2, 0));
        assert_eq!(cookbook.import(FILE.as_bytes()).unwrap(), counts(0, 2));
        assert!(cookbook.import(b"not json").is_err());

        let reopened = Cookbook::open(&folder.0, false).unwrap();
        assert_eq!(reopened.len(), 2);
        let soup = reopened
            .get(reopened.saved_from("https://example.com/soup").unwrap())
            .unwrap();
        assert_eq!(soup.notes.as_deref(), Some("Good cold"));
        assert_eq!(soup.ingredients[0].items, ["2 leeks"]);
        // A link that isn't a web link must not end up on a page.
        assert_eq!(reopened.search("crackers", "")[0].recipe.source_url, None);
        // The app's own export can be imported again.
        assert_eq!(
            cookbook.import(&reopened.export()).unwrap().already_saved,
            2
        );
    }

    #[test]
    fn search_needs_every_word() {
        let folder = TempFolder::new("search");
        let cookbook = Cookbook::open(&folder.0, false).unwrap();
        cookbook.import(FILE.as_bytes()).unwrap();
        assert_eq!(cookbook.search("SOUP leek", "").len(), 1);
        assert_eq!(cookbook.search("soup crackers", "").len(), 0);
        assert_eq!(cookbook.search("", "").len(), 2);
    }

    #[test]
    fn removed_ids_are_not_reused_and_photos_must_be_pictures() {
        let folder = TempFolder::new("remove");
        let cookbook = Cookbook::open(&folder.0, false).unwrap();
        cookbook.import(FILE.as_bytes()).unwrap();
        assert!(!cookbook.keep_photo(2, b"<svg onload=alert(1)>"));
        assert!(cookbook.keep_photo(2, b"\xff\xd8\xff\xe0"));
        cookbook.remove(2).unwrap();
        assert!(!cookbook.has_photo(2) && !cookbook.keep_photo(2, b"\xff\xd8\xff\xe0"));
        cookbook.import(FILE.as_bytes()).unwrap();
        assert!(cookbook.get(2).is_none() && cookbook.get(3).is_some());
    }

    #[test]
    fn collections_group_recipes() {
        let folder = TempFolder::new("collections");
        let cookbook = Cookbook::open(&folder.0, false).unwrap();
        cookbook.import(FILE.as_bytes()).unwrap();
        cookbook
            .set_collection("", "Weeknight,  easy", &[1, 2])
            .unwrap();
        cookbook.set_collection("", "Smoker", &[2]).unwrap();
        let expected = [("Smoker".to_owned(), 1), ("Weeknight easy".to_owned(), 2)];
        assert_eq!(cookbook.collections(), expected);
        assert!(cookbook.set_collection("", "smoker", &[1]).is_err());

        cookbook
            .set_collection("Weeknight easy", "Weeknight", &[1])
            .unwrap();
        assert_eq!(cookbook.search("", "weeknight").len(), 1);
        assert_eq!(cookbook.search("soup", "Smoker").len(), 0);
        cookbook.set_collection("Smoker", "Smoker", &[]).unwrap();
        assert_eq!(cookbook.collections(), [("Weeknight".to_owned(), 1)]);
    }

    #[test]
    fn a_damaged_file_is_left_alone() {
        let folder = TempFolder::new("damaged");
        fs::write(folder.0.join("cookbook.json"), "{oops").unwrap();
        assert!(Cookbook::open(&folder.0, false).is_err());
        assert_eq!(
            fs::read_to_string(folder.0.join("cookbook.json")).unwrap(),
            "{oops"
        );
    }

    #[test]
    fn a_folder_inside_the_container_is_refused() {
        let folder = TempFolder::new("unmapped");
        assert!(Cookbook::open(&folder.0, true).is_err());
    }
}
