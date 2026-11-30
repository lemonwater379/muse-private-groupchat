mod avatars;
mod db;
mod messages;
mod server;
mod util;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), &'static str> {
    let admin_token = env::var("GROUPCHAT_ADMIN_TOKEN")
        .map_err(|_| "GROUPCHAT_ADMIN_TOKEN must be set")?;
    if admin_token.trim().is_empty() {
        return Err("GROUPCHAT_ADMIN_TOKEN must not be empty");
    }
    let admin_hash = util::sha256_hex(&[admin_token.as_bytes()]);
    drop(admin_token);

    let database_path = env::var_os("GROUPCHAT_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./groupchat.db"));
    let connection = db::open(&database_path)?;
    let port = listen_port()?;
    let listener = tiny_http::Server::http((std::net::Ipv4Addr::LOCALHOST, port))
        .map_err(|_| "could not bind group chat listener")?;
    eprintln!("group chat server listening on 127.0.0.1:{port}");
    server::App::new(connection, admin_hash).serve(listener);
    Ok(())
}

#[cfg(not(debug_assertions))]
fn listen_port() -> Result<u16, &'static str> {
    Ok(8765)
}

#[cfg(debug_assertions)]
fn listen_port() -> Result<u16, &'static str> {
    match env::var("GROUPCHAT_TEST_PORT") {
        Ok(value) => value
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("invalid debug test port"),
        Err(env::VarError::NotPresent) => Ok(8765),
        Err(_) => Err("invalid debug test port"),
    }
}
