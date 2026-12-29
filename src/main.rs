mod cookbook;
mod fetch;
mod groceries;
mod recipe;
mod scale;
mod units;
mod web;

use std::{env, path::PathBuf, process::ExitCode, sync::Arc};

use cookbook::Cookbook;
use fetch::Fetcher;
use web::look_up;

/// Where the container keeps saved recipes, unless `DATA_DIR` says otherwise.
const CONTAINER_DATA: &str = "/data";

const DEFAULT_USER_AGENT: &str = concat!(
    "Mozilla/5.0 (compatible; justtherecipe/",
    env!("CARGO_PKG_VERSION"),
    "; personal recipe viewer)"
);

/// `justtherecipe check <link>...` tries links and prints what was found.
async fn check(fetcher: &Fetcher, links: &[String]) -> ExitCode {
    let mut failed = false;
    for link in links {
        match look_up(fetcher, link).await {
            Ok(recipe) => {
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

/// The container starts as root so that it can take ownership of the mapped
/// folder, whoever created it. It then continues as an ordinary user:
/// `PUID`/`PGID`, or Unraid's usual `nobody:users`.
fn give_up_root(data: &std::path::Path) -> Result<(), String> {
    use nix::unistd::{Gid, Uid, geteuid, setgid, setgroups, setuid};
    if !geteuid().is_root() {
        return Ok(());
    }
    let id = |name: &str, default: u32| match env::var(name) {
        Err(_) => Ok(default),
        Ok(value) => value
            .parse()
            .ok()
            .filter(|id| *id != 0)
            .ok_or(format!("{name} must be a number above 0")),
    };
    let (user, group) = (id("PUID", 99)?, id("PGID", 100)?);
    if data.is_dir()
        && let Err(error) = std::os::unix::fs::chown(data, Some(user), Some(group))
    {
        eprintln!("Could not take ownership of {}: {error}", data.display());
    }
    setgroups(&[])
        .and_then(|()| setgid(Gid::from_raw(group)))
        .and_then(|()| setuid(Uid::from_raw(user)))
        .map_err(|error| format!("Could not switch to user {user}: {error}"))
}

fn main() -> ExitCode {
    let chosen = env::var_os("DATA_DIR").map(PathBuf::from);
    let data = chosen.clone().unwrap_or_else(|| CONTAINER_DATA.into());
    if env::args().len() == 1
        && let Err(problem) = give_up_root(&data)
    {
        eprintln!("{problem}");
        return ExitCode::FAILURE;
    }
    run(data, chosen.is_none())
}

#[tokio::main]
async fn run(data: PathBuf, must_be_mapped: bool) -> ExitCode {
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

    let cookbook = Cookbook::open(&data, must_be_mapped);
    if let Err(problem) = &cookbook {
        eprintln!("Saving recipes is off: {problem}");
    }
    let app = web::App::new(fetcher, cookbook.map(Arc::new));
    app.fetch_missing_photos();

    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Could not listen on port {port}: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("Listening on port {port}");
    match axum::serve(listener, web::router(app))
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
