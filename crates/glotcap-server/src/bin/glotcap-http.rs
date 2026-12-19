//! Long-lived MCP-over-HTTP host for the GlotCap synthetic session runtime.
//!
//! Serves the five committed Hydra-generated tools at `POST /mcp`. Output is
//! SYNTHETIC (a sample counter), never speech recognition.

use glotcap_server::{AppState, Config, mcp_http_router};

const DEFAULT_BIND: &str = "127.0.0.1:8944";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind = std::env::var("GLOTCAP_HTTP_BIND").unwrap_or_else(|_| DEFAULT_BIND.to_owned());
    let state = AppState::synthetic(Config::default());
    let app = mcp_http_router(state.clone()).map_err(std::io::Error::other)?;
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    println!("glotcap MCP HTTP (SYNTHETIC) listening on http://{bind}/mcp");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    state.shutdown().await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.expect("ctrl-c handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
