mod fetch;
mod recipe;

use std::{env, process::ExitCode};

use askama::Template;
use axum::{
    Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;

use fetch::{Fetcher, link_from};
use recipe::Recipe;

const DEFAULT_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (compatible; justtherecipe/",
    env!("CARGO_PKG_VERSION"),
    "; personal recipe viewer)"
);

const NO_RECIPE: &str = "No recipe was found on that page. It may be a list of recipes, or the site may only show the recipe after the page has loaded.";

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage<'a> {
    pasted: &'a str,
    problem: Option<String>,
    source: Option<String>,
}

#[derive(Template)]
#[template(path = "recipe.html")]
struct RecipePage<'a> {
    recipe: &'a Recipe,
    source: &'a str,
    site: &'a str,
}

#[derive(Deserialize)]
struct Paste {
    #[serde(default)]
    url: String,
}

/// Downloads a page and finds its recipe. Also returns the page's address.
async fn look_up(fetcher: &Fetcher, pasted: &str) -> Result<(Recipe, url::Url), String> {
    let link = link_from(pasted).map_err(|error| error.to_string())?;
    let (html, link) = fetcher
        .page(link)
        .await
        .map_err(|error| error.to_string())?;
    // Parsing a big page takes a while, so keep it off the async threads.
    let recipe = tokio::task::spawn_blocking(move || recipe::extract(&html))
        .await
        .ok()
        .flatten()
        .ok_or(NO_RECIPE)?;
    Ok((recipe, link))
}

async fn home(State(fetcher): State<Fetcher>, Query(paste): Query<Paste>) -> Response {
    let pasted = paste.url.trim();
    if pasted.is_empty() {
        return page(
            StatusCode::OK,
            &HomePage {
                pasted: "",
                problem: None,
                source: None,
            },
        );
    }
    match look_up(&fetcher, pasted).await {
        Ok((recipe, link)) => page(
            StatusCode::OK,
            &RecipePage {
                recipe: &recipe,
                source: link.as_str(),
                site: link
                    .host_str()
                    .unwrap_or_default()
                    .trim_start_matches("www."),
            },
        ),
        Err(problem) => page(
            StatusCode::UNPROCESSABLE_ENTITY,
            &HomePage {
                pasted,
                problem: Some(problem),
                source: link_from(pasted).ok().map(String::from),
            },
        ),
    }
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
                (header::REFERRER_POLICY, "no-referrer"),
            ],
            Html(html),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
}

fn app(fetcher: Fetcher) -> Router {
    Router::new()
        .route("/", get(home))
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
        .route("/healthz", get(|| async { "ok" }))
        .with_state(fetcher)
}

/// `justtherecipe check <link>...` tries links and prints what was found.
async fn check(fetcher: &Fetcher, links: &[String]) -> ExitCode {
    let mut failed = false;
    for link in links {
        match look_up(fetcher, link).await {
            Ok((recipe, _)) => {
                let total = |sections: &[recipe::Section]| {
                    sections.iter().map(|s| s.items.len()).sum::<usize>()
                };
                println!(
                    "OK    {link}\n      {}: {} ingredients, {} steps, from {}",
                    recipe.title,
                    total(&recipe.ingredients),
                    total(&recipe.steps),
                    recipe.found_by,
                );
            }
            Err(problem) => {
                failed = true;
                println!("FAIL  {link}\n      {problem}");
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Asks the running app whether it is up. The container image has no curl.
async fn healthcheck(port: u16) -> ExitCode {
    let answer = reqwest::Client::builder().no_proxy().build().map(|client| {
        client
            .get(format!("http://127.0.0.1:{port}/healthz"))
            .send()
    });
    match answer {
        Ok(request) => match request.await {
            Ok(response) if response.status().is_success() => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        },
        Err(_) => ExitCode::FAILURE,
    }
}

async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate()).expect("can listen for SIGTERM");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let port = match env::var("PORT").map(|port| port.parse()) {
        Err(_) => 8080,
        Ok(Ok(port)) => port,
        Ok(Err(_)) => {
            eprintln!("PORT must be a number from 1 to 65535");
            return ExitCode::FAILURE;
        }
    };
    let user_agent = env::var("USER_AGENT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_USER_AGENT.into());
    let fetcher = match Fetcher::new(&user_agent) {
        Ok(fetcher) => fetcher,
        Err(error) => {
            eprintln!("Could not start: {error}");
            return ExitCode::FAILURE;
        }
    };

    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") if args.len() > 1 => return check(&fetcher, &args[1..]).await,
        Some("healthcheck") => return healthcheck(port).await,
        Some(_) => {
            eprintln!("Usage: justtherecipe [check <link>...]");
            return ExitCode::FAILURE;
        }
        None => {}
    }

    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Could not listen on port {port}: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("Listening on port {port}");
    match axum::serve(listener, app(fetcher))
        .with_graceful_shutdown(stop_signal())
        .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Server stopped: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_text_is_escaped() {
        let recipe = Recipe {
            title: "<script>alert(1)</script>".into(),
            ingredients: vec![recipe::Section {
                name: None,
                items: vec!["<img src=x>".into()],
            }],
            ..Recipe::default()
        };
        let html = RecipePage {
            recipe: &recipe,
            source: "https://example.com/\"onclick=\"x",
            site: "example.com",
        }
        .render()
        .unwrap();
        assert!(
            !html.contains("<script>") && !html.contains("<img") && !html.contains("\"onclick")
        );
    }
}
