//! The pages.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use askama::Template;
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use url::Url;

use crate::{
    cookbook::{Cookbook, Imported},
    fetch::{Fetcher, link_from},
    recipe::{self, Recipe},
};

const NO_RECIPE: &str = "No recipe was found on that page. It may be a list of recipes, or the site may only show the recipe after the page has loaded.";
const MAX_IMPORT_BYTES: usize = 20 * 1024 * 1024;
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

struct Card {
    id: u64,
    title: String,
    total_time: Option<String>,
    has_photo: bool,
}

#[derive(Template, Default)]
#[template(path = "home.html")]
struct HomePage {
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
    fn new(app: &App, search: &str) -> Self {
        let mut page = Self {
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
                        has_photo: cookbook.has_photo(saved.id),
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

#[derive(Template)]
#[template(path = "recipe.html")]
struct RecipePage<'a> {
    recipe: &'a Recipe,
    site: String,
    has_photo: bool,
    place: Place,
}

impl<'a> RecipePage<'a> {
    fn new(recipe: &'a Recipe, place: Place, has_photo: bool) -> Self {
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
        Self {
            recipe,
            site,
            has_photo,
            place,
        }
    }
}

#[derive(Template)]
#[template(path = "import.html")]
struct ImportPage {
    saving_off: Option<String>,
    problem: Option<String>,
    done: Option<Imported>,
}

#[derive(Template)]
#[template(path = "message.html")]
struct MessagePage {
    message: String,
}

#[derive(Deserialize)]
struct HomeQuery {
    #[serde(default)]
    url: String,
    #[serde(default)]
    q: String,
}

#[derive(Deserialize)]
struct Link {
    url: String,
}

async fn home(State(app): State<App>, Query(query): Query<HomeQuery>) -> Response {
    let pasted = query.url.trim();
    if pasted.is_empty() {
        return page(StatusCode::OK, &HomePage::new(&app, query.q.trim()));
    }
    match look_up(&app.fetcher, pasted).await {
        Ok(recipe) => {
            app.remember(&recipe);
            let source = recipe.source_url.as_deref().unwrap_or_default();
            let place = match &app.cookbook {
                Err(_) => Place::Unsaved,
                Ok(cookbook) => cookbook
                    .saved_from(source)
                    .map_or(Place::CanSave, Place::AlreadySaved),
            };
            page(StatusCode::OK, &RecipePage::new(&recipe, place, false))
        }
        Err(problem) => page(
            StatusCode::UNPROCESSABLE_ENTITY,
            &HomePage {
                pasted: pasted.to_owned(),
                problem: Some(problem),
                source: link_from(pasted).ok().map(String::from),
                ..HomePage::new(&app, "")
            },
        ),
    }
}

async fn save(State(app): State<App>, Form(link): Form<Link>) -> Response {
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
        Err(problem) => message(StatusCode::UNPROCESSABLE_ENTITY, problem),
    }
}

async fn saved_recipe(State(app): State<App>, Path(id): Path<u64>) -> Response {
    let Ok(cookbook) = &app.cookbook else {
        return not_found().await;
    };
    match cookbook.get(id) {
        Some(recipe) => page(
            StatusCode::OK,
            &RecipePage::new(&recipe, Place::InCookbook(id), cookbook.has_photo(id)),
        ),
        None => not_found().await,
    }
}

async fn remove(State(app): State<App>, Path(id): Path<u64>) -> Response {
    match app.cookbook.and_then(|cookbook| cookbook.remove(id)) {
        Ok(()) => Redirect::to("/").into_response(),
        Err(problem) => message(StatusCode::INTERNAL_SERVER_ERROR, problem),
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

async fn import_form(State(app): State<App>) -> Response {
    page(
        StatusCode::OK,
        &ImportPage {
            saving_off: app.cookbook.err(),
            problem: None,
            done: None,
        },
    )
}

async fn import_file(State(app): State<App>, mut form: Multipart) -> Response {
    let result = async {
        let cookbook = app.cookbook.clone()?;
        let unreadable = |_| "The file couldn’t be read. It may be too large.".to_owned();
        while let Some(field) = form.next_field().await.map_err(unreadable)? {
            if field.name() == Some("file") {
                return cookbook.import(&field.bytes().await.map_err(unreadable)?);
            }
        }
        Err("Choose a file first.".to_owned())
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
            saving_off,
            problem,
            done,
        },
    )
}

async fn export(State(app): State<App>) -> Response {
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
        Err(problem) => message(StatusCode::NOT_FOUND, problem),
    }
}

async fn not_found() -> Response {
    message(StatusCode::NOT_FOUND, "There is no recipe here.".into())
}

fn message(status: StatusCode, message: String) -> Response {
    page(status, &MessagePage { message })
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
        .route("/recipes/{id}/remove", post(remove))
        .route("/photos/{id}", get(photo))
        .route(
            "/import",
            get(import_form)
                .post(import_file)
                .layer(DefaultBodyLimit::max(MAX_IMPORT_BYTES)),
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
    use crate::{cookbook::tests::TempFolder, recipe::Section};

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
        let html = RecipePage::new(&recipe, Place::CanSave, false)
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

        send("/recipes/1/remove", &address, "").await.unwrap();
        assert!(!read("/").await.contains("Beef stew"));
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
}
