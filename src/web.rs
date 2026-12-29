//! The pages.

use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
};

use askama::Template;
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Multipart, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use url::Url;

use crate::{
    cookbook::{Cookbook, Imported},
    fetch::{Fetcher, link_from},
    recipe::{self, Recipe, Section},
    scale,
};

const NO_RECIPE: &str = "No recipe was found on that page. It may be a list of recipes, or the site may only show the recipe after the page has loaded.";
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;
const REMEMBERED_RECIPES: usize = 30;

#[derive(Clone)]
pub struct App {
    fetcher: Fetcher,
    /// The cookbook, or why saving is off.
    cookbook: Result<Arc<Cookbook>, String>,
    /// Recipes just looked at, so saving one needn't download it again.
    recent: Arc<Mutex<VecDeque<Recipe>>>,
    fetching_photos: Arc<tokio::sync::Mutex<()>>,
}

impl App {
    pub fn new(fetcher: Fetcher, cookbook: Result<Arc<Cookbook>, String>) -> Self {
        Self {
            fetcher,
            cookbook,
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

impl<S: Send + Sync> FromRequestParts<S> for Theme {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let cookies = parts.headers.get_all(header::COOKIE).iter();
        Ok(cookies
            .filter_map(|cookies| cookies.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .find_map(|cookie| cookie.trim().strip_prefix("theme="))
            .map(Self::named)
            .unwrap_or_default())
    }
}

#[derive(Deserialize)]
struct ThemeChoice {
    theme: String,
}

async fn choose_theme(headers: HeaderMap, Form(choice): Form<ThemeChoice>) -> Response {
    // Back to the page the button was on. Only the path is used, so this
    // can't be made to lead to another site.
    let back = headers
        .get(header::REFERER)
        .and_then(|link| Url::parse(link.to_str().ok()?).ok())
        .map(|link| link[url::Position::BeforePath..url::Position::AfterQuery].to_owned())
        .filter(|path| path.starts_with('/') && !path.starts_with("//"))
        .unwrap_or_else(|| "/".into());
    let cookie = format!(
        "theme={}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly",
        Theme::named(&choice.theme).id()
    );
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
    cards: Vec<Card>,
}

impl HomePage {
    fn new(app: &App, theme: Theme, search: &str) -> Self {
        let mut page = Self {
            theme,
            search: search.to_owned(),
            ..Self::default()
        };
        match &app.cookbook {
            Err(problem) => page.saving_off = Some(problem.clone()),
            Ok(cookbook) => {
                page.saved_count = cookbook.len();
                page.cards = cookbook
                    .search(search)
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
    scaler: Scaler,
    site: String,
    photo: Option<String>,
    place: Place,
}

impl<'a> RecipePage<'a> {
    fn new(
        theme: Theme,
        recipe: &'a Recipe,
        place: Place,
        photo: Option<String>,
        wanted: Option<&str>,
    ) -> Self {
        let source = recipe
            .source_url
            .as_deref()
            .and_then(|s| Url::parse(s).ok());
        let site = source
            .as_ref()
            .and_then(Url::host_str)
            .unwrap_or_default()
            .trim_start_matches("www.")
            .to_owned();

        let known = recipe.servings.as_deref().and_then(scale::servings_in);
        let original = known.unwrap_or(1.0);
        let now = wanted
            .and_then(|wanted| wanted.trim().parse::<f64>().ok())
            .filter(|wanted| (0.1..=10_000.0).contains(wanted))
            .unwrap_or(original);
        let factor = now / original;
        let is_changed = now != original;
        let (path, source_field) = match place {
            Place::InCookbook(id) => (format!("/recipes/{id}"), None),
            _ => ("/".to_owned(), recipe.source_url.clone()),
        };
        let query = match &source_field {
            Some(source) => {
                let source: String =
                    url::form_urlencoded::byte_serialize(source.as_bytes()).collect();
                format!("url={source}&")
            }
            None => String::new(),
        };
        let ingredients = recipe
            .ingredients
            .iter()
            .map(|section| IngredientList {
                name: section.name.clone(),
                items: section
                    .items
                    .iter()
                    .map(|line| {
                        let scaled = is_changed
                            .then(|| scale::ingredient(line, factor))
                            .flatten();
                        Ingredient {
                            is_unchanged: is_changed
                                && scaled.is_none()
                                && line.contains(|c: char| c.is_numeric()),
                            text: scaled.unwrap_or_else(|| line.clone()),
                        }
                    })
                    .collect(),
            })
            .collect();
        Self {
            theme,
            recipe,
            servings: recipe
                .servings
                .as_deref()
                .map(|text| match is_changed {
                    true => scale::servings_text(text, factor),
                    false => text.to_owned(),
                })
                .filter(|_| known.is_some() || !is_changed),
            ingredients,
            scaler: Scaler {
                label: match (&recipe.servings, known) {
                    (_, None) => "Batches",
                    (Some(text), _) if !text.to_lowercase().contains("serv") => "Makes",
                    _ => "Servings",
                },
                link: format!("{path}?{query}servings="),
                source: source_field,
                path,
                now,
                original,
            },
            site,
            photo,
            place,
        }
    }
}

/// A recipe as text boxes. The same names are used in the form.
#[derive(Template, Deserialize)]
#[template(path = "edit.html")]
struct EditPage {
    #[serde(skip)]
    theme: Theme,
    #[serde(skip)]
    id: u64,
    #[serde(skip)]
    problem: Option<String>,
    title: String,
    servings: String,
    total_time: String,
    ingredients: String,
    steps: String,
    notes: String,
}

impl EditPage {
    fn new(theme: Theme, id: u64, recipe: Recipe) -> Self {
        Self {
            theme,
            id,
            problem: None,
            title: recipe.title,
            servings: recipe.servings.unwrap_or_default(),
            total_time: recipe.total_time.unwrap_or_default(),
            ingredients: Section::to_text(&recipe.ingredients, "\n"),
            steps: Section::to_text(&recipe.steps, "\n\n"),
            notes: recipe.notes.unwrap_or_default(),
        }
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
            title: self.title.clone(),
            servings: Some(servings),
            total_time: Some(self.total_time.clone()),
            ingredients: Section::from_text(&self.ingredients),
            steps: Section::from_text(&self.steps),
            notes: Some(self.notes.replace("\r\n", "\n")),
            ..Recipe::default()
        }
    }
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

async fn home(State(app): State<App>, theme: Theme, Query(query): Query<HomeQuery>) -> Response {
    let pasted = query.url.trim();
    if pasted.is_empty() {
        return page(StatusCode::OK, &HomePage::new(&app, theme, query.q.trim()));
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
                &RecipePage::new(theme, &recipe, place, None, query.servings.as_deref()),
            )
        }
        Err(problem) => page(
            StatusCode::UNPROCESSABLE_ENTITY,
            &HomePage {
                pasted: pasted.to_owned(),
                problem: Some(problem),
                source: link_from(pasted).ok().map(String::from),
                ..HomePage::new(&app, theme, "")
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
    match app.cookbook.ok().and_then(|cookbook| cookbook.get(id)) {
        Some(recipe) => page(StatusCode::OK, &EditPage::new(theme, id, recipe)),
        None => not_found(theme).await,
    }
}

async fn edit(
    State(app): State<App>,
    theme: Theme,
    Path(id): Path<u64>,
    Form(form): Form<EditPage>,
) -> Response {
    let result = app
        .cookbook
        .and_then(|cookbook| cookbook.update(id, form.recipe()));
    match result {
        Ok(()) => Redirect::to(&format!("/recipes/{id}")).into_response(),
        // Show the form again with everything that was typed.
        Err(problem) => page(
            StatusCode::UNPROCESSABLE_ENTITY,
            &EditPage {
                theme,
                id,
                problem: Some(problem),
                ..form
            },
        ),
    }
}

async fn upload_photo(
    State(app): State<App>,
    theme: Theme,
    Path(id): Path<u64>,
    form: Multipart,
) -> Response {
    let result = async {
        let cookbook = app.cookbook.clone()?;
        let bytes = uploaded_file(form).await?;
        match cookbook.keep_photo(id, &bytes) {
            true => Ok(()),
            false => {
                Err("That file couldn’t be used. Choose a JPEG, PNG, WebP, GIF or AVIF photo.")
            }
        }
        .map_err(str::to_owned)
    };
    match result.await {
        Ok(()) => Redirect::to(&format!("/recipes/{id}")).into_response(),
        Err(problem) => message(theme, StatusCode::UNPROCESSABLE_ENTITY, problem),
    }
}

/// The contents of the form's `file` field.
async fn uploaded_file(mut form: Multipart) -> Result<Vec<u8>, String> {
    let unreadable = |_| "The file couldn’t be read. It may be larger than 20 MB.".to_owned();
    while let Some(field) = form.next_field().await.map_err(unreadable)? {
        if field.name() == Some("file") {
            let bytes = field.bytes().await.map_err(unreadable)?;
            if !bytes.is_empty() {
                return Ok(bytes.into());
            }
        }
    }
    Err("Choose a file first.".to_owned())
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
                    "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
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
        .route("/recipes/{id}/edit", get(edit_form).post(edit))
        .route(
            "/recipes/{id}/photo",
            post(upload_photo).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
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
        let html = RecipePage::new(Theme::Auto, &recipe, Place::CanSave, None, None)
            .render()
            .unwrap();
        assert!(
            !html.contains("<script>") && !html.contains("<img") && !html.contains("\"onclick")
        );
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
        let edit = "title=Lamb+stew&servings=2&total_time=&ingredients=1+cup+peas&steps=%23+Day+1%0D%0ASimmer.&notes=";
        let edited = send("/recipes/1/edit", &address, edit).await.unwrap();
        assert_eq!(edited.url().path(), "/recipes/1");
        let html = read("/recipes/1?servings=4").await;
        for expected in [
            "Lamb stew",
            "4 servings",
            "2 cups peas",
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
        let empty = "title=&servings=&total_time=&ingredients=Peas&steps=&notes=Typed";
        let refused = send("/recipes/1/edit", &address, empty).await.unwrap();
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
