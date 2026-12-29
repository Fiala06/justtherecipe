//! The family's one shared grocery list, in its own small file.

use std::{
    fs, io,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};

use crate::cookbook::{CANNOT_WRITE, write_whole};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub text: String,
    /// The recipe it is for. `None` for things added by hand.
    pub recipe: Option<String>,
    pub done: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct List {
    next_id: u64,
    items: Vec<Item>,
}

pub struct Groceries {
    file: PathBuf,
    list: Mutex<List>,
}

impl Groceries {
    pub fn open(file: PathBuf) -> Result<Self, String> {
        let list = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                format!("The grocery list in groceries.json can’t be read ({error}). The file was left as it is.")
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => List::default(),
            Err(error) => return Err(format!("groceries.json can’t be opened ({error}).")),
        };
        Ok(Self {
            file,
            list: Mutex::new(list),
        })
    }

    fn list(&self) -> MutexGuard<'_, List> {
        self.list
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
    }

    fn change(&self, edit: impl FnOnce(&mut List)) -> Result<(), String> {
        let mut current = self.list();
        let mut next = current.clone();
        edit(&mut next);
        serde_json::to_vec_pretty(&next)
            .map_err(io::Error::from)
            .and_then(|bytes| write_whole(&self.file, &bytes))
            .map_err(|error| {
                eprintln!("Could not write groceries.json: {error}");
                CANNOT_WRITE.to_owned()
            })?;
        *current = next;
        Ok(())
    }

    pub fn items(&self) -> Vec<Item> {
        self.list().items.clone()
    }

    /// Adds a recipe's ingredients. If the recipe is on the list already, its
    /// old lines are replaced, so changing the servings doesn't double them.
    pub fn add_recipe(&self, recipe: &str, lines: Vec<String>) -> Result<(), String> {
        self.change(|list| {
            list.items
                .retain(|item| item.recipe.as_deref() != Some(recipe));
            for line in lines {
                push(list, line, Some(recipe.to_owned()));
            }
        })
    }

    /// Adds things typed by hand, one per line.
    pub fn add(&self, text: &str) -> Result<(), String> {
        self.change(|list| {
            for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                push(list, line.to_owned(), None);
            }
        })
    }

    pub fn set_done(&self, id: u64, done: bool) -> Result<(), String> {
        self.change(|list| {
            for item in list.items.iter_mut().filter(|item| item.id == id) {
                item.done = done;
            }
        })
    }

    pub fn clear(&self, only_done: bool) -> Result<(), String> {
        self.change(|list| list.items.retain(|item| only_done && !item.done))
    }
}

fn push(list: &mut List, text: String, recipe: Option<String>) {
    // Ids are never reused, so a page left open can't tick the wrong thing.
    list.next_id += 1;
    list.items.push(Item {
        id: list.next_id,
        text,
        recipe,
        done: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookbook::tests::TempFolder;

    #[test]
    fn the_list_is_kept_and_recipes_are_not_doubled() {
        let folder = TempFolder::new("groceries");
        let file = folder.0.join("groceries.json");
        let list = Groceries::open(file.clone()).unwrap();
        list.add(" Milk \n\nPaper towels").unwrap();
        list.add_recipe("Soup", vec!["2 leeks".into(), "Stock".into()])
            .unwrap();
        list.add_recipe("Soup", vec!["4 leeks".into()]).unwrap();
        let milk = list.items()[0].id;
        list.set_done(milk, true).unwrap();

        let list = Groceries::open(file).unwrap();
        let texts = |list: &Groceries| {
            list.items()
                .into_iter()
                .map(|item| item.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(&list), ["Milk", "Paper towels", "4 leeks"]);
        list.clear(true).unwrap();
        assert_eq!(texts(&list), ["Paper towels", "4 leeks"]);
        list.clear(false).unwrap();
        assert!(list.items().is_empty());
        list.add("Eggs").unwrap();
        assert!(list.items()[0].id > milk);
    }
}
