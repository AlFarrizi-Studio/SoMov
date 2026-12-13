//! SoMov native server binary.

use somov_server::{AppState, ServerConfig, ServerError, run};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    let config = match ServerConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("SoMov configuration error: {error}");
            std::process::exit(1);
        }
    };

    let filter = EnvFilter::try_new(&config.log_filter).unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let state = match AppState::from_env(
        config.experimental,
        config.api_key.clone(),
        config.bitchord.clone(),
        config.mochy.clone(),
        config.cache.clone(),
    )
    .await
    {
        Ok(state) => state,
        Err(error) => {
            tracing::error!(%error, "SoMov failed to initialize providers");
            std::process::exit(1);
        }
    };

    if let Err(error) = run(config, state).await {
        let exit = matches!(error, ServerError::Bind(_) | ServerError::Serve(_));
        tracing::error!(%error, "SoMov server stopped");
        if exit {
            std::process::exit(1);
        }
    }
}
