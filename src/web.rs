//! The pages.

use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
};

use askama::Template;
use axum::{
    Form, Router,
    extract::{
        DefaultBodyLimit, FromRequestParts, Multipart, Path, Query, RawForm, Request, State,
    },
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use url::Url;

use crate::{
    cookbook::{Cookbook, Imported, picture_type},
    fetch::{Fetcher, link_from},
    groceries::{Groceries, Item},
    recipe::{self, Recipe, Section},
    scale,
    units::{self, Units},
};

const NO_RECIPE: &str = "No recipe was found on that page. It may be a list of recipes, or the site may only show the recipe after the page has loaded.";
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;
const REMEMBERED_RECIPES: usize = 30;

#[derive(Clone)]
pub struct App {
    fetcher: Fetcher,
    /// The cookbook, or why saving is off.
    cookbook: Result<Arc<Cookbook>, String>,
    groceries: Result<Arc<Groceries>, String>,
    /// Recipes just looked at, so saving one needn't download it again.
    recent: Arc<Mutex<VecDeque<Recipe>>>,
    fetching_photos: Arc<tokio::sync::Mutex<()>>,
}

impl App {
    pub fn new(fetcher: Fetcher, cookbook: Result<Arc<Cookbook>, String>) -> Self {
        let groceries = cookbook
            .as_ref()
            .map_err(String::clone)
            .and_then(|cookbook| Groceries::open(cookbook.folder().join("groceries.json")))
            .map(Arc::new);
        Self {
            fetcher,
            cookbook,
            groceries,
            recent: Arc::default(),
            fetching_photos: Arc::default(),
        }
    }

    fn remember(&self, recipe: &Recipe) {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|old| old.source_url != recipe.source_url);
        recent.push_front(recipe.clone());
        recent.truncate(REMEMBERED_RECIPES);
    }

    fn remembered(&self, link: &str) -> Option<Recipe> {
        let recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent
            .iter()
            .find(|recipe| recipe.source_url.as_deref() == Some(link))
            .cloned()
    }

    /// Copies photos from the original sites in the background, one at a time.
    /// Any that fail are tried again when the app next starts.
    pub fn fetch_missing_photos(&self) {
        let Ok(cookbook) = self.cookbook.clone() else {
            return;
        };
        let app = self.clone();
        tokio::spawn(async move {
            let _one_at_a_time = app.fetching_photos.lock().await;
            for (id, link) in cookbook.missing_photos() {
                let site = link.host_str().unwrap_or_default().to_owned();
                match app.fetcher.image(link).await {
                    Ok(bytes) if cookbook.keep_photo(id, &bytes) => {}
                    Ok(_) => eprintln!("No usable photo for recipe {id} from {site}"),
                    Err(error) => eprintln!("No photo for recipe {id} from {site}: {error}"),
                }
            }
        });
    }
}

/// Downloads a page and finds its recipe.
pub async fn look_up(fetcher: &Fetcher, pasted: &str) -> Result<Recipe, String> {
    let link = link_from(pasted).map_err(|error| error.to_string())?;
    let (html, link) = fetcher
        .page(link)
        .await
        .map_err(|error| error.to_string())?;
    // Parsing a big page takes a while, so keep it off the async threads.
    let mut recipe = tokio::task::spawn_blocking(move || recipe::extract(&html))
        .await
        .ok()
        .flatten()
        .ok_or(NO_RECIPE)?;
    recipe.image_url = recipe
        .image_url
        .and_then(|image| link.join(&image).ok())
        .map(String::from);
    recipe.source_url = Some(link.into());
    Ok(recipe)
}

/// Which colours to use. Kept in a cookie, so each device has its own.
#[derive(Clone, Copy, Default, PartialEq)]
enum Theme {
    #[default]
    Auto,
    Light,
    Dark,
}

impl Theme {
    const ALL: [Self; 3] = [Self::Auto, Self::Light, Self::Dark];

    fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    fn is(self, other: &Self) -> bool {
        self == *other
    }

    fn named(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|theme| theme.id() == name)
            .unwrap_or_default()
    }
}

/// A choice kept in a cookie by [`choose`].
fn cookie<'a>(parts: &'a Parts, name: &str) -> &'a str {
    let cookies = parts.headers.get_all(header::COOKIE).iter();
    cookies
        .filter_map(|cookies| cookies.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find(|(found, _)| *found == name)
        .map_or("", |(_, value)| value)
}

impl<S: Send + Sync> FromRequestParts<S> for Theme {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Self::named(cookie(parts, "theme")))
    }
}

impl Units {
    const ALL: [Self; 3] = [Self::AsWritten, Self::Us, Self::Metric];

    fn id(self) -> &'static str {
        match self {
            Self::AsWritten => "original",
            Self::Us => "us",
            Self::Metric => "metric",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AsWritten => "As written",
            Self::Us => "US",
            Self::Metric => "Metric",
        }
    }

    fn is(self, other: &Self) -> bool {
        self == *other
    }

    fn named(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|units| units.id() == name)
            .unwrap_or_default()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Units {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Self::named(cookie(parts, "units")))
    }
}

#[derive(Deserialize)]
struct ThemeChoice {
    theme: String,
}

#[derive(Deserialize)]
struct UnitsChoice {
    units: String,
}

async fn choose_theme(headers: HeaderMap, Form(choice): Form<ThemeChoice>) -> Response {
    choose(&headers, "theme", Theme::named(&choice.theme).id())
}

async fn choose_units(headers: HeaderMap, Form(choice): Form<UnitsChoice>) -> Response {
    choose(&headers, "units", Units::named(&choice.units).id())
}

fn choose(headers: &HeaderMap, name: &str, value: &str) -> Response {
    // Back to the page the button was on. Only the path is used, so this
    // can't be made to lead to another site.
    let back = headers
        .get(header::REFERER)
        .and_then(|link| Url::parse(link.to_str().ok()?).ok())
        .map(|link| link[url::Position::BeforePath..url::Position::AfterQuery].to_owned())
        .filter(|path| path.starts_with('/') && !path.starts_with("//"))
        .unwrap_or_else(|| "/".into());
    let cookie = format!("{name}={value}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly");
    ([(header::SET_COOKIE, cookie)], Redirect::to(&back)).into_response()
}

/// Changes when the photo does, so browsers don't show the old one.
fn photo_link(cookbook: &Cookbook, id: u64) -> Option<String> {
    let version = cookbook.photo_version(id)?;
    Some(format!("/photos/{id}?v={version}"))
}

struct Card {
    id: u64,
    title: String,
    total_time: Option<String>,
    photo: Option<String>,
}

/// Turns text into part of a link.
fn encoded(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

#[derive(Template, Default)]
#[template(path = "home.html")]
struct HomePage {
    theme: Theme,
    pasted: String,
    problem: Option<String>,
    source: Option<String>,
    /// Why saving is off, if it is.
    saving_off: Option<String>,
    saved_count: usize,
    search: String,
    /// The collection being shown, or nothing for all recipes.
    collection: String,
    collections: Vec<(String, usize)>,
    cards: Vec<Card>,
}

impl HomePage {
    fn new(app: &App, theme: Theme, search: &str, collection: &str) -> Self {
        let mut page = Self {
            theme,
            search: search.to_owned(),
            collection: collection.to_owned(),
            ..Self::default()
        };
        match &app.cookbook {
            Err(problem) => page.saving_off = Some(problem.clone()),
            Ok(cookbook) => {
                page.saved_count = cookbook.len();
                page.collections = cookbook.collections();
                page.cards = cookbook
                    .search(search, collection)
                    .into_iter()
                    .map(|saved| Card {
                        id: saved.id,
                        photo: photo_link(cookbook, saved.id),
                        title: saved.recipe.title,
                        total_time: saved.recipe.total_time,
                    })
                    .collect();
            }
        }
        page
    }
}

enum Place {
    /// Not saved, and saving is off.
    Unsaved,
    CanSave,
    AlreadySaved(u64),
    InCookbook(u64),
}

/// The buttons for changing the number of servings.
struct Scaler {
    /// What is being counted, such as "Servings".
    label: &'static str,
    /// The page to come back to, up to and including `servings=`.
    link: String,
    /// The link a not-yet-saved recipe came from, needed to show it again.
    source: Option<String>,
    path: String,
    now: f64,
    original: f64,
}

impl Scaler {
    fn is_changed(&self) -> bool {
        self.now != self.original
    }

    fn shown(&self) -> String {
        scale::plain(self.now)
    }

    fn original_shown(&self) -> String {
        scale::plain(self.original)
    }

    fn reset(&self) -> String {
        format!("{}{}", self.link, self.original_shown())
    }

    fn fewer(&self) -> Option<String> {
        let fewer = (self.now - 1.0).ceil();
        (fewer >= 1.0).then(|| format!("{}{}", self.link, scale::plain(fewer)))
    }

    fn more(&self) -> String {
        format!("{}{}", self.link, scale::plain((self.now + 1.0).floor()))
    }
}

/// A recipe's ingredients for a number of servings, in the chosen units.
struct Portion {
    /// Servings in the recipe as written, if it says.
    known: Option<f64>,
    now: f64,
    original: f64,
}

impl Portion {
    fn new(recipe: &Recipe, wanted: Option<&str>) -> Self {
        let known = recipe.servings.as_deref().and_then(scale::servings_in);
        let original = known.unwrap_or(1.0);
        let now = wanted
            .and_then(|wanted| wanted.trim().parse::<f64>().ok())
            .filter(|wanted| (0.1..=10_000.0).contains(wanted))
            .unwrap_or(original);
        Self {
            known,
            now,
            original,
        }
    }

    fn is_changed(&self) -> bool {
        self.now != self.original
    }

    fn factor(&self) -> f64 {
        self.now / self.original
    }

    fn ingredients(&self, recipe: &Recipe, units: Units) -> Vec<IngredientList> {
        let show = |line: &String| {
            let scaled = self
                .is_changed()
                .then(|| scale::ingredient(line, self.factor()))
                .flatten();
            Ingredient {
                is_unchanged: self.is_changed()
                    && scaled.is_none()
                    && line.contains(|c: char| c.is_numeric()),
                text: units::ingredient(scaled.as_ref().unwrap_or(line), units),
            }
        };
        let sections = recipe.ingredients.iter();
        sections
            .map(|section| IngredientList {
                name: section.name.clone(),
                items: section.items.iter().map(show).collect(),
            })
            .collect()
    }
}

struct Ingredient {
    text: String,
    /// Has a number that couldn't be scaled with the rest.
    is_unchanged: bool,
}

struct IngredientList {
    name: Option<String>,
    items: Vec<Ingredient>,
}

#[derive(Template)]
#[template(path = "recipe.html")]
struct RecipePage<'a> {
    theme: Theme,
    recipe: &'a Recipe,
    servings: Option<String>,
    ingredients: Vec<IngredientList>,
    steps: Vec<Section>,
    units: Units,
    /// The original page, or this one for recipes without a link.
    copy_link: String,
    /// Whether there is a grocery list to add to.
    can_shop: bool,
    scaler: Scaler,
    site: String,
    photo: Option<String>,
    place: Place,
}

impl<'a> RecipePage<'a> {
    fn new(
        theme: Theme,
        units: Units,
        recipe: &'a Recipe,
        place: Place,
        photo: Option<String>,
        wanted: Option<&str>,
    ) -> Self {
        let site = site_name(recipe.source_url.as_deref().unwrap_or_default());

        let portion = Portion::new(recipe, wanted);
        let is_changed = portion.is_changed();
        let (path, source_field) = match place {
            Place::InCookbook(id) => (format!("/recipes/{id}"), None),
            _ => ("/".to_owned(), recipe.source_url.clone()),
        };
        let query = match &source_field {
            Some(source) => {
                format!("url={}&", encoded(source))
            }
            None => String::new(),
        };
        let steps = recipe.steps.iter().map(|section| Section {
            name: section.name.clone(),
            items: section
                .items
                .iter()
                .map(|step| units::temperatures(step, units))
                .collect(),
        });
        Self {
            theme,
            recipe,
            servings: recipe
                .servings
                .as_deref()
                .map(|text| match is_changed {
                    true => scale::servings_text(text, portion.factor()),
                    false => text.to_owned(),
                })
                .filter(|_| portion.known.is_some() || !is_changed),
            ingredients: portion.ingredients(recipe, units),
            steps: steps.collect(),
            units,
            can_shop: !matches!(place, Place::Unsaved),
            copy_link: recipe.source_url.clone().unwrap_or_else(|| path.clone()),
            scaler: Scaler {
                label: match (&recipe.servings, portion.known) {
                    (_, None) => "Batches",
                    (Some(text), _) if !text.to_lowercase().contains("serv") => "Makes",
                    _ => "Servings",
                },
                link: format!("{path}?{query}servings="),
                source: source_field,
                path,
                now: portion.now,
                original: portion.original,
            },
            site,
            photo,
            place,
        }
    }
}

/// A recipe as text boxes. The same names are used in the form.
#[derive(Template, Default)]
#[template(path = "edit.html")]
struct EditPage {
    theme: Theme,
    /// `None` for a new recipe.
    id: Option<u64>,
    photo: Option<String>,
    source: Option<String>,
    known_collections: Vec<String>,
    problem: Option<String>,
    title: String,
    servings: String,
    /// The time before editing, kept if the two choices below aren't changed.
    total_time: String,
    hours: String,
    minutes: String,
    ingredients: String,
    steps: String,
    notes: String,
    collections: String,
}

impl EditPage {
    fn new(theme: Theme, id: u64, recipe: Recipe, cookbook: &Cookbook) -> Self {
        let total_time = recipe.total_time.unwrap_or_default();
        let (hours, minutes) = time_choice(&total_time);
        Self {
            theme,
            hours,
            minutes,
            id: Some(id),
            photo: photo_link(cookbook, id),
            source: recipe.source_url,
            known_collections: collection_names(cookbook),
            problem: None,
            collections: recipe.collections.join(", "),
            title: recipe.title,
            servings: recipe.servings.unwrap_or_default(),
            total_time,
            ingredients: Section::to_text(&recipe.ingredients, "\n"),
            steps: Section::to_text(&recipe.steps, "\n\n"),
            notes: recipe.notes.unwrap_or_default(),
        }
    }

    fn from_form(fields: &Fields) -> Self {
        let text = |name| fields.one(name).to_owned();
        Self {
            title: text("title"),
            servings: text("servings"),
            total_time: text("total_time"),
            hours: text("hours"),
            minutes: text("minutes"),
            ingredients: text("ingredients"),
            steps: text("steps"),
            notes: text("notes"),
            collections: text("collections"),
            ..Self::default()
        }
    }

    fn site(&self) -> String {
        site_name(self.source.as_deref().unwrap_or_default())
    }

    fn has_other_time(&self) -> bool {
        !self.total_time.is_empty() && recipe::minutes_in(&self.total_time).is_none()
    }

    fn hour_choices(&self) -> Vec<String> {
        choices((0..=24).chain([36, 48, 72]), &self.hours)
    }

    fn minute_choices(&self) -> Vec<String> {
        choices((0..60).step_by(5), &self.minutes)
    }

    fn time(&self) -> Option<String> {
        let chosen = (self.hours.clone(), self.minutes.clone());
        if chosen == time_choice(&self.total_time) {
            return Some(self.total_time.clone());
        }
        let number = |text: &str| text.parse::<u32>().unwrap_or(0).min(9999);
        recipe::time_text(number(&self.hours) * 60 + number(&self.minutes))
    }

    fn recipe(&self) -> Recipe {
        let servings = self.servings.trim();
        let servings = match servings {
            "1" => "1 serving".to_owned(),
            _ if !servings.is_empty() && servings.chars().all(|c| c.is_ascii_digit()) => {
                format!("{servings} servings")
            }
            _ => servings.to_owned(),
        };
        Recipe {
            title: self.title.split_whitespace().collect::<Vec<_>>().join(" "),
            servings: Some(servings),
            total_time: self.time(),
            ingredients: Section::from_text(&self.ingredients),
            steps: Section::from_text(&self.steps),
            notes: Some(self.notes.replace("\r\n", "\n")),
            collections: self.collections.split(',').map(str::to_owned).collect(),
            ..Recipe::default()
        }
    }
}

/// What the hour and minute lists show for a time, or nothing in either.
fn time_choice(text: &str) -> (String, String) {
    match recipe::minutes_in(text) {
        Some(total) => ((total / 60).to_string(), (total % 60).to_string()),
        None => (String::new(), String::new()),
    }
}

/// The usual choices, and the current one if it isn't among them.
fn choices(usual: impl Iterator<Item = u32>, current: &str) -> Vec<String> {
    let mut numbers: Vec<u32> = usual.chain(current.parse()).collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers.iter().map(u32::to_string).collect()
}

/// "example.com" from a link, or nothing if it isn't one.
fn site_name(link: &str) -> String {
    let link = Url::parse(link).ok();
    let host = link.as_ref().and_then(Url::host_str).unwrap_or_default();
    host.trim_start_matches("www.").to_owned()
}

fn collection_names(cookbook: &Cookbook) -> Vec<String> {
    let collections = cookbook.collections().into_iter();
    collections.map(|(name, _)| name).collect()
}

#[derive(Template)]
#[template(path = "import.html")]
struct ImportPage {
    theme: Theme,
    saving_off: Option<String>,
    problem: Option<String>,
    done: Option<Imported>,
}

#[derive(Template)]
#[template(path = "message.html")]
struct MessagePage {
    theme: Theme,
    message: String,
}

#[derive(Deserialize)]
struct HomeQuery {
    #[serde(default)]
    url: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    c: String,
    servings: Option<String>,
}

#[derive(Deserialize)]
struct SavedQuery {
    servings: Option<String>,
}

#[derive(Deserialize)]
struct Link {
    url: String,
}

/// The link in what was typed in the search box, if there is one. Sharing from
/// an app often puts words around it.
fn link_in(typed: &str) -> Option<&str> {
    let mut words = typed.split_whitespace();
    let full = |word: &&str| word.starts_with("https://") || word.starts_with("http://");
    words.clone().find(full).or_else(|| {
        let only = words.next().filter(|_| words.next().is_none())?;
        let host = only.split(['/', '?', '#']).next()?;
        let (name, ending) = host.rsplit_once('.')?;
        let is_host = !name.is_empty()
            && ending.len() >= 2
            && ending.chars().all(|c| c.is_ascii_alphabetic());
        is_host.then_some(only)
    })
}

async fn home(
    State(app): State<App>,
    theme: Theme,
    units: Units,
    Query(query): Query<HomeQuery>,
) -> Response {
    let pasted = query.url.trim();
    if let (true, Some(link)) = (pasted.is_empty(), link_in(&query.q)) {
        return Redirect::to(&format!("/?url={}", encoded(link))).into_response();
    }
    if pasted.is_empty() {
        return page(
            StatusCode::OK,
            &HomePage::new(&app, theme, query.q.trim(), query.c.trim()),
        );
    }
    // Changing the servings shows the same recipe again, so skip the download.
    let again = query.servings.is_some().then(|| app.remembered(pasted));
    let found = match again.flatten() {
        Some(recipe) => Ok(recipe),
        None => look_up(&app.fetcher, pasted).await,
    };
    match found {
        Ok(recipe) => {
            app.remember(&recipe);
            let source = recipe.source_url.as_deref().unwrap_or_default();
            let place = match &app.cookbook {
                Err(_) => Place::Unsaved,
                Ok(cookbook) => cookbook
                    .saved_from(source)
                    .map_or(Place::CanSave, Place::AlreadySaved),
            };
            page(
                StatusCode::OK,
                &RecipePage::new(
                    theme,
                    units,
                    &recipe,
                    place,
                    None,
                    query.servings.as_deref(),
                ),
            )
        }
        Err(problem) => page(
            StatusCode::UNPROCESSABLE_ENTITY,
            &HomePage {
                pasted: pasted.to_owned(),
                problem: Some(problem),
                source: link_from(pasted).ok().map(String::from),
                ..HomePage::new(&app, theme, "", "")
            },
        ),
    }
}

async fn save(State(app): State<App>, theme: Theme, Form(link): Form<Link>) -> Response {
    let result = async {
        let cookbook = app.cookbook.clone()?;
        let recipe = match app.remembered(&link.url) {
            Some(recipe) => recipe,
            None => look_up(&app.fetcher, &link.url).await?,
        };
        cookbook.save(recipe)
    };
    match result.await {
        Ok(id) => {
            app.fetch_missing_photos();
            Redirect::to(&format!("/recipes/{id}")).into_response()
        }
        Err(problem) => message(theme, StatusCode::UNPROCESSABLE_ENTITY, problem),
    }
}

async fn saved_recipe(
    State(app): State<App>,
    theme: Theme,
    units: Units,
    Path(id): Path<u64>,
    Query(query): Query<SavedQuery>,
) -> Response {
    let Ok(cookbook) = &app.cookbook else {
        return not_found(theme).await;
    };
    match cookbook.get(id) {
        Some(recipe) => page(
            StatusCode::OK,
            &RecipePage::new(
                theme,
                units,
                &recipe,
                Place::InCookbook(id),
                photo_link(cookbook, id),
                query.servings.as_deref(),
            ),
        ),
        None => not_found(theme).await,
    }
}

async fn edit_form(State(app): State<App>, theme: Theme, Path(id): Path<u64>) -> Response {
    let Ok(cookbook) = app.cookbook else {
        return not_found(theme).await;
    };
    match cookbook.get(id) {
        Some(recipe) => page(StatusCode::OK, &EditPage::new(theme, id, recipe, &cookbook)),
        None => not_found(theme).await,
    }
}

async fn new_form(State(app): State<App>, theme: Theme) -> Response {
    match app.cookbook {
        Ok(cookbook) => page(
            StatusCode::OK,
            &EditPage {
                theme,
                known_collections: collection_names(&cookbook),
                ..EditPage::default()
            },
        ),
        Err(problem) => message(theme, StatusCode::CONFLICT, problem),
    }
}

async fn edit(
    State(app): State<App>,
    theme: Theme,
    Path(id): Path<u64>,
    form: Multipart,
) -> Response {
    save_form(&app, theme, Some(id), form).await
}

async fn create(State(app): State<App>, theme: Theme, form: Multipart) -> Response {
    save_form(&app, theme, None, form).await
}

/// Saves and shows the recipe, or shows the form again with what was typed.
async fn save_form(app: &App, theme: Theme, id: Option<u64>, form: Multipart) -> Response {
    let (fields, photo) = match read_upload(form).await {
        Ok(read) => read,
        Err(problem) => return message(theme, StatusCode::UNPROCESSABLE_ENTITY, problem),
    };
    let form = EditPage::from_form(&fields);
    let result = app.cookbook.clone().and_then(|cookbook| {
        // Checked first, so a bad photo doesn't leave the rest half done.
        if photo.as_deref().is_some_and(|it| picture_type(it).is_none()) {
            return Err(
                "That photo couldn’t be used, so nothing was saved yet. Choose a JPEG, PNG, WebP, GIF or AVIF photo."
                    .to_owned(),
            );
        }
        let id = match id {
            Some(id) => cookbook.update(id, form.recipe()).map(|()| id)?,
            None => cookbook.create(form.recipe())?,
        };
        Ok((id, photo.is_none_or(|photo| cookbook.keep_photo(id, &photo))))
    });
    let problem = match result {
        Ok((id, true)) => return Redirect::to(&format!("/recipes/{id}")).into_response(),
        Ok((_, false)) => {
            let problem = "The recipe was saved, but its photo couldn’t be stored.";
            return message(theme, StatusCode::INTERNAL_SERVER_ERROR, problem.into());
        }
        Err(problem) => problem,
    };
    let cookbook = app.cookbook.as_ref().ok();
    let saved = id.and_then(|id| cookbook?.get(id));
    page(
        StatusCode::UNPROCESSABLE_ENTITY,
        &EditPage {
            theme,
            id,
            photo: id.and_then(|id| photo_link(cookbook?, id)),
            source: saved.and_then(|recipe| recipe.source_url),
            known_collections: cookbook
                .map(|book| collection_names(book))
                .unwrap_or_default(),
            problem: Some(problem),
            ..form
        },
    )
}

/// The fields of a form where one name can appear several times.
struct Fields(Vec<(String, String)>);

impl Fields {
    fn read(body: &[u8]) -> Self {
        Self(url::form_urlencoded::parse(body).into_owned().collect())
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.0.iter().filter(move |(found, _)| found == name);
        named.map(|(_, value)| value.as_str())
    }

    fn one<'a>(&'a self, name: &'a str) -> &'a str {
        self.all(name).next().unwrap_or_default()
    }

    fn numbers<T: std::str::FromStr>(&self, name: &str) -> Vec<T> {
        self.all(name)
            .filter_map(|value| value.parse().ok())
            .collect()
    }
}

struct Choice {
    id: u64,
    title: String,
    is_in: bool,
}

#[derive(Template)]
#[template(path = "collection.html")]
struct CollectionPage {
    theme: Theme,
    problem: Option<String>,
    /// The name before editing, or nothing for a new collection.
    old: String,
    name: String,
    recipes: Vec<Choice>,
}

#[derive(Deserialize)]
struct CollectionQuery {
    #[serde(default)]
    name: String,
}

async fn collection_form(
    State(app): State<App>,
    theme: Theme,
    Query(query): Query<CollectionQuery>,
) -> Response {
    let cookbook = match app.cookbook {
        Ok(cookbook) => cookbook,
        Err(problem) => return message(theme, StatusCode::CONFLICT, problem),
    };
    let inside: Vec<u64> = match query.name.is_empty() {
        true => Vec::new(),
        false => cookbook
            .search("", &query.name)
            .iter()
            .map(|saved| saved.id)
            .collect(),
    };
    page(
        StatusCode::OK,
        &collection_page(theme, &cookbook, &query.name, &query.name, &inside),
    )
}

fn collection_page(
    theme: Theme,
    cookbook: &Cookbook,
    old: &str,
    name: &str,
    inside: &[u64],
) -> CollectionPage {
    let recipes = cookbook.search("", "").into_iter();
    CollectionPage {
        theme,
        problem: None,
        old: old.to_owned(),
        name: name.to_owned(),
        recipes: recipes
            .map(|saved| Choice {
                id: saved.id,
                is_in: inside.contains(&saved.id),
                title: saved.recipe.title,
            })
            .collect(),
    }
}

async fn save_collection(State(app): State<App>, theme: Theme, RawForm(body): RawForm) -> Response {
    let cookbook = match app.cookbook {
        Ok(cookbook) => cookbook,
        Err(problem) => return message(theme, StatusCode::CONFLICT, problem),
    };
    let form = Fields::read(&body);
    let (old, name, ids) = (form.one("old"), form.one("name"), form.numbers("id"));
    match cookbook.set_collection(old, name, &ids) {
        Ok(()) if ids.is_empty() => Redirect::to("/").into_response(),
        Ok(()) => {
            // The name may have been tidied up, so ask the cookbook for it.
            let saved = ids.iter().find_map(|id| cookbook.get(*id));
            let name = saved.and_then(|recipe| recipe.collections.last().cloned());
            Redirect::to(&format!("/?c={}", encoded(&name.unwrap_or_default()))).into_response()
        }
        Err(problem) => page(
            StatusCode::UNPROCESSABLE_ENTITY,
            &CollectionPage {
                problem: Some(problem),
                ..collection_page(theme, &cookbook, old, name, &ids)
            },
        ),
    }
}

struct GroceryGroup {
    recipe: Option<String>,
    items: Vec<Item>,
}

#[derive(Template)]
#[template(path = "groceries.html")]
struct GroceriesPage {
    theme: Theme,
    problem: Option<String>,
    groups: Vec<GroceryGroup>,
    /// What is still to buy, one item per line.
    to_buy: String,
}

async fn groceries(State(app): State<App>, theme: Theme) -> Response {
    let (problem, items) = match &app.groceries {
        Ok(groceries) => (None, groceries.items()),
        Err(problem) => (Some(problem.clone()), Vec::new()),
    };
    let to_buy: Vec<&str> = items
        .iter()
        .filter(|item| !item.done)
        .map(|item| item.text.as_str())
        .collect();
    let to_buy = to_buy.join("\n");
    let mut groups: Vec<GroceryGroup> = Vec::new();
    for item in items {
        match groups.iter_mut().find(|group| group.recipe == item.recipe) {
            Some(group) => group.items.push(item),
            None => groups.push(GroceryGroup {
                recipe: item.recipe.clone(),
                items: vec![item],
            }),
        }
    }
    // Things added by hand come first.
    groups.sort_by_key(|group| group.recipe.is_some());
    page(
        StatusCode::OK,
        &GroceriesPage {
            theme,
            problem,
            groups,
            to_buy,
        },
    )
}

/// Adds a recipe's ingredients, or something typed by hand.
async fn add_groceries(
    State(app): State<App>,
    theme: Theme,
    units: Units,
    RawForm(body): RawForm,
) -> Response {
    let form = Fields::read(&body);
    let result = async {
        let groceries = app.groceries.clone()?;
        let recipe = if let Ok(id) = form.one("recipe").parse() {
            let cookbook = app.cookbook.clone()?;
            cookbook
                .get(id)
                .ok_or("That recipe is no longer in the cookbook.")?
        } else if !form.one("url").is_empty() {
            match app.remembered(form.one("url")) {
                Some(recipe) => recipe,
                None => look_up(&app.fetcher, form.one("url")).await?,
            }
        } else {
            return groceries.add(form.one("item"));
        };
        let have: Vec<usize> = form.numbers("have");
        let lists = Portion::new(&recipe, Some(form.one("servings"))).ingredients(&recipe, units);
        let lines = lists.into_iter().flat_map(|list| list.items).enumerate();
        let needed = lines.filter(|(index, _)| !have.contains(index));
        groceries.add_recipe(&recipe.title, needed.map(|(_, line)| line.text).collect())
    };
    grocery_answer(theme, result.await)
}

#[derive(Deserialize)]
struct Tick {
    done: u8,
}

async fn tick(
    State(app): State<App>,
    theme: Theme,
    Path(id): Path<u64>,
    Form(tick): Form<Tick>,
) -> Response {
    let result = app.groceries;
    grocery_answer(
        theme,
        result.and_then(|list| list.set_done(id, tick.done == 1)),
    )
}

#[derive(Deserialize)]
struct Clear {
    what: String,
}

async fn clear_groceries(
    State(app): State<App>,
    theme: Theme,
    Form(clear): Form<Clear>,
) -> Response {
    let result = app.groceries;
    grocery_answer(
        theme,
        result.and_then(|list| list.clear(clear.what != "all")),
    )
}

fn grocery_answer(theme: Theme, result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Redirect::to("/groceries").into_response(),
        Err(problem) => message(theme, StatusCode::UNPROCESSABLE_ENTITY, problem),
    }
}

/// The text fields of a form, and its `file` if one was chosen.
async fn read_upload(mut form: Multipart) -> Result<(Fields, Option<Vec<u8>>), String> {
    let unreadable = |_| "The file couldn’t be read. It may be larger than 20 MB.".to_owned();
    let (mut fields, mut file) = (Vec::new(), None);
    while let Some(field) = form.next_field().await.map_err(unreadable)? {
        let name = field.name().unwrap_or_default().to_owned();
        let bytes = field.bytes().await.map_err(unreadable)?;
        if name != "file" {
            fields.push((name, String::from_utf8_lossy(&bytes).into_owned()));
        } else if !bytes.is_empty() {
            file = Some(bytes.into());
        }
    }
    Ok((Fields(fields), file))
}

/// The contents of the form's `file` field.
async fn uploaded_file(form: Multipart) -> Result<Vec<u8>, String> {
    let (_, file) = read_upload(form).await?;
    file.ok_or_else(|| "Choose a file first.".to_owned())
}

async fn remove(State(app): State<App>, theme: Theme, Path(id): Path<u64>) -> Response {
    match app.cookbook.and_then(|cookbook| cookbook.remove(id)) {
        Ok(()) => Redirect::to("/").into_response(),
        Err(problem) => message(theme, StatusCode::INTERNAL_SERVER_ERROR, problem),
    }
}

async fn photo(State(app): State<App>, Path(id): Path<u64>) -> Response {
    match app.cookbook.ok().and_then(|cookbook| cookbook.photo(id)) {
        Some((kind, bytes)) => (
            [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "private, max-age=604800"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn import_form(State(app): State<App>, theme: Theme) -> Response {
    page(
        StatusCode::OK,
        &ImportPage {
            theme,
            saving_off: app.cookbook.err(),
            problem: None,
            done: None,
        },
    )
}

async fn import_file(State(app): State<App>, theme: Theme, form: Multipart) -> Response {
    let result = async {
        let cookbook = app.cookbook.clone()?;
        cookbook.import(&uploaded_file(form).await?)
    };
    let (status, problem, done) = match result.await {
        Ok(done) => {
            app.fetch_missing_photos();
            (StatusCode::OK, None, Some(done))
        }
        Err(problem) => (StatusCode::UNPROCESSABLE_ENTITY, Some(problem), None),
    };
    let saving_off = app.cookbook.err();
    page(
        status,
        &ImportPage {
            theme,
            saving_off,
            problem,
            done,
        },
    )
}

async fn export(State(app): State<App>, theme: Theme) -> Response {
    match app.cookbook {
        Ok(cookbook) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"cookbook.json\"",
                ),
            ],
            cookbook.export(),
        )
            .into_response(),
        Err(problem) => message(theme, StatusCode::NOT_FOUND, problem),
    }
}

async fn not_found(theme: Theme) -> Response {
    message(
        theme,
        StatusCode::NOT_FOUND,
        "There is no recipe here.".into(),
    )
}

fn message(theme: Theme, status: StatusCode, message: String) -> Response {
    page(status, &MessagePage { theme, message })
}

fn page(status: StatusCode, template: &impl Template) -> Response {
    match template.render() {
        Ok(html) => (
            status,
            [
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; style-src 'self'; img-src 'self' blob:; script-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                // Not "no-referrer": that would hide the Origin checked below.
                (header::REFERRER_POLICY, "same-origin"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Html(html),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// There is no login, so another website open in a family member's browser
/// could otherwise send forms here and change the cookbook.
async fn only_own_forms(request: Request, next: Next) -> Response {
    if request.method() == Method::POST && !is_own_form(request.headers()) {
        return message(
            Theme::default(),
            StatusCode::FORBIDDEN,
            "That request came from another website, so it was ignored.".into(),
        );
    }
    next.run(request).await
}

fn is_own_form(headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true; // Not a browser.
    };
    let sender = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.split_once("://"))
        .map(|(_, host)| host);
    // Behind a reverse proxy, the address in the browser is the forwarded one.
    sender.is_some() && (sender == text("host") || sender == text("x-forwarded-host"))
}

fn asset(content_type: &'static str, body: impl IntoResponse) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/recipes", post(save))
        .route("/recipes/{id}", get(saved_recipe))
        .route(
            "/recipes/{id}/edit",
            get(edit_form)
                .post(edit)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route(
            "/new",
            get(new_form)
                .post(create)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/collection", get(collection_form).post(save_collection))
        .route("/groceries", get(groceries).post(add_groceries))
        .route("/groceries/clear", post(clear_groceries))
        .route("/groceries/{id}", post(tick))
        .route("/units", post(choose_units))
        .route("/theme", post(choose_theme))
        .route("/recipes/{id}/remove", post(remove))
        .route("/photos/{id}", get(photo))
        .route(
            "/import",
            get(import_form)
                .post(import_file)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/cookbook.json", get(export))
        .route(
            "/style.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../static/style.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../static/app.js"),
                )
            }),
        )
        .route(
            "/editor.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../static/editor.js"),
                )
            }),
        )
        .route(
            "/icon.svg",
            get(|| async { asset("image/svg+xml", include_str!("../static/icon.svg")) }),
        )
        .route(
            "/icon.png",
            get(|| async { asset("image/png", include_bytes!("../static/icon.png").as_slice()) }),
        )
        .route("/healthz", get(|| async { "ok" }))
        .fallback(not_found)
        .layer(middleware::from_fn(only_own_forms))
        .with_state(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookbook::tests::TempFolder;

    #[test]
    fn recipe_text_is_escaped() {
        let recipe = Recipe {
            title: "<script>alert(1)</script>".into(),
            source_url: Some("https://example.com/\"onclick=\"x".into()),
            ingredients: vec![Section {
                name: None,
                items: vec!["<img src=x>".into()],
            }],
            ..Recipe::default()
        };
        let html = RecipePage::new(
            Theme::Auto,
            Units::AsWritten,
            &recipe,
            Place::CanSave,
            None,
            None,
        )
        .render()
        .unwrap();
        assert!(
            !html.contains("<script>")
                && !html.contains("<img src=x")
                && !html.contains("\"onclick")
        );
    }

    #[test]
    fn links_are_told_from_searches() {
        for (typed, link) in [
            ("https://example.com/stew", Some("https://example.com/stew")),
            (
                "Try this! http://example.com/a?b=c",
                Some("http://example.com/a?b=c"),
            ),
            (" www.example.com/stew ", Some("www.example.com/stew")),
            ("example.com", Some("example.com")),
            ("beef stew", None),
            ("1.5 cups", None),
            ("1.5", None),
            ("st.", None),
            ("mac & cheese", None),
            ("", None),
        ] {
            assert_eq!(link_in(typed), link, "{typed}");
        }
    }

    async fn start(cookbook: Result<Arc<Cookbook>, String>) -> (App, String) {
        let app = App::new(Fetcher::new("test").unwrap(), cookbook);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let service = router(app.clone());
        tokio::spawn(async move { axum::serve(listener, service).await });
        (app, address)
    }

    #[tokio::test]
    async fn a_recipe_can_be_saved_found_and_removed() {
        let folder = TempFolder::new("web");
        let cookbook = Arc::new(Cookbook::open(&folder.0, false).unwrap());
        let (app, address) = start(Ok(cookbook)).await;
        let link = "https://example.com/stew";
        app.remember(&Recipe {
            title: "Beef stew".into(),
            source_url: Some(link.into()),
            ingredients: vec![Section {
                name: None,
                items: vec!["Beef".into()],
            }],
            ..Recipe::default()
        });
        let browser = reqwest::Client::builder().no_proxy().build().unwrap();
        let send = |path: &str, origin: &str, body: &'static str| {
            browser
                .post(format!("{address}{path}"))
                .header("origin", origin)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body)
                .send()
        };
        // The edit form is sent in parts, because it can hold a photo.
        let send_parts = |path: &str, body: &str, photo: Option<&[u8]>| {
            let mut parts = Vec::new();
            for (name, value) in url::form_urlencoded::parse(body.as_bytes()) {
                parts.extend(
                    format!(
                        "--XX\r\ncontent-disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                    )
                    .bytes(),
                );
            }
            // Browsers send an empty file when none is chosen.
            parts.extend(
                b"--XX\r\ncontent-disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\n",
            );
            parts.extend(photo.unwrap_or_default());
            parts.extend(b"\r\n--XX--\r\n");
            browser
                .post(format!("{address}{path}"))
                .header("origin", &address)
                .header("content-type", "multipart/form-data; boundary=XX")
                .body(parts)
                .send()
        };
        let form = "url=https%3A%2F%2Fexample.com%2Fstew";
        let read = async |path: &str| {
            let response = browser
                .get(format!("{address}{path}"))
                .send()
                .await
                .unwrap();
            response.text().await.unwrap()
        };

        for other in ["https://evil.example", "null"] {
            let refused = send("/recipes", other, form).await.unwrap();
            assert_eq!(refused.status(), 403);
        }
        let saved = send("/recipes", &address, form).await.unwrap();
        assert_eq!(
            (saved.status().as_u16(), saved.url().path()),
            (200, "/recipes/1")
        );
        assert!(read("/?q=beef").await.contains("Beef stew"));
        assert!(!read("/?q=chicken").await.contains("Beef stew"));

        // Twice as many servings, then an edit, then an edit that can't work.
        let edit = "title=Lamb+stew&servings=2&total_time=5+minutes&hours=1&minutes=30&ingredients=1+cup+peas&steps=%23+Day+1%0D%0ASimmer.&notes=";
        let edited = send_parts("/recipes/1/edit", edit, None).await.unwrap();
        assert_eq!(edited.url().path(), "/recipes/1");
        let html = read("/recipes/1?servings=4").await;
        for expected in [
            "Lamb stew",
            "4 servings",
            "2 cups peas",
            "1 hr 30 min",
            "Day 1",
            "example.com",
        ] {
            assert!(html.contains(expected), "{expected}");
        }
        assert!(
            read("/recipes/1?servings=nonsense")
                .await
                .contains("1 cup peas")
        );
        // Onto the grocery list for four, except the first ingredient.
        send("/groceries", &address, "recipe=1&servings=4")
            .await
            .unwrap();
        assert!(read("/groceries").await.contains("2 cups peas"));
        send("/groceries", &address, "recipe=1&servings=4&have=0")
            .await
            .unwrap();
        assert!(!read("/groceries").await.contains("2 cups peas"));

        let new =
            "title=Toast&servings=&total_time=&ingredients=Bread&steps=&notes=&collections=Easy";
        let png = include_bytes!("../static/icon.png");
        let made = send_parts("/new", new, Some(png)).await.unwrap();
        assert_eq!(made.url().path(), "/recipes/2");
        assert!(made.text().await.unwrap().contains("/photos/2?v="));
        // A file that isn't a photo saves nothing, and keeps what was typed.
        let refused = send_parts(
            "/recipes/2/edit",
            "title=Burnt&ingredients=Bread",
            Some(b"x"),
        );
        let refused = refused.await.unwrap();
        assert_eq!(refused.status(), 422);
        assert!(refused.text().await.unwrap().contains("Burnt"));
        assert!(!read("/recipes/2").await.contains("Burnt"));
        let group = send(
            "/collection",
            &address,
            "old=Easy&name=Quick+%26+easy&id=1&id=2",
        );
        assert_eq!(group.await.unwrap().url().query(), Some("c=Quick+%26+easy"));
        assert!(read("/?c=quick+%26+easy").await.contains("Lamb stew"));
        send("/recipes/2/remove", &address, "").await.unwrap();

        let empty = "title=&servings=&total_time=&ingredients=Peas&steps=&notes=Typed";
        let refused = send_parts("/recipes/1/edit", empty, None).await.unwrap();
        assert_eq!(refused.status(), 422);
        assert!(refused.text().await.unwrap().contains("Typed"));

        send("/recipes/1/remove", &address, "").await.unwrap();
        assert!(!read("/").await.contains("Lamb stew"));
    }

    #[tokio::test]
    async fn the_home_page_says_when_saving_is_off() {
        let (_, address) = start(Err("Add a path.".into())).await;
        let browser = reqwest::Client::builder().no_proxy().build().unwrap();
        let html = browser
            .get(address)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(html.contains("Add a path."));
    }

    #[tokio::test]
    async fn the_theme_is_remembered_and_returns_to_the_same_page() {
        let (_, address) = start(Err("Off.".into())).await;
        let browser = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let choose = async |referer: String| {
            let response = browser
                .post(format!("{address}/theme"))
                .header("referer", referer)
                .header("content-type", "application/x-www-form-urlencoded")
                .body("theme=dark")
                .send()
                .await
                .unwrap();
            let text = |name| response.headers()[name].to_str().unwrap().to_owned();
            (text("location"), text("set-cookie"))
        };
        let (back, cookie) = choose(format!("{address}/recipes/1?servings=4")).await;
        assert_eq!(back, "/recipes/1?servings=4");
        assert!(cookie.starts_with("theme=dark;"));
        assert_eq!(
            choose("https://evil.example//evil.example/".into()).await.0,
            "/"
        );

        let home = browser
            .get(&address)
            .header("cookie", "a=b; theme=dark")
            .send();
        assert!(
            home.await
                .unwrap()
                .text()
                .await
                .unwrap()
                .contains("data-theme=\"dark\"")
        );
    }
}
