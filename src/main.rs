use fleureau_be::{api::App, push::Push, store::Store};
use std::env;
use std::error::Error;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

const PORT: u16 = 8080;

fn main() -> Result<(), Box<dyn Error>> {
    if env::args().nth(1).as_deref() == Some("healthcheck") {
        return check_health();
    }
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,tower_http::trace=debug,tower_http::trace::on_request=off,tower_http::trace::on_eos=off"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .init();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve())
}

async fn serve() -> Result<(), Box<dyn Error>> {
    let path = PathBuf::from(env::var("DATABASE_PATH").unwrap_or("/data/fleureau.db".into()));
    let push = match env::var("FCM_SERVICE_ACCOUNT_FILE") {
        Ok(file) if !file.is_empty() => Some(Push::from_file(file.as_ref())?),
        _ => None,
    };
    let push_enabled = push.is_some();
    let app = App::new(Store::open(&path)?, push, Arc::new(unix_seconds));
    let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], PORT))).await?;
    tracing::info!(PORT, push_enabled, "listening");
    axum::serve(listener, app.router())
        .with_graceful_shutdown(stopped())
        .await?;
    Ok(())
}

fn unix_seconds() -> i64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_secs().cast_signed())
}

async fn stopped() {
    let mut terminate = signal(SignalKind::terminate()).expect("SIGTERM can be handled");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

fn check_health() -> Result<(), Box<dyn Error>> {
    let mut stream = TcpStream::connect(("127.0.0.1", PORT))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(b"GET /healthz HTTP/1.0\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    if answer.split(' ').nth(1) == Some("204") {
        Ok(())
    } else {
        Err("unhealthy".into())
    }
}
