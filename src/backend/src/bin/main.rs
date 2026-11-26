use dotenvy::dotenv;
use loco_link_shortener::app::App;
use loco_rs::cli;
use migration::Migrator;
use tracing::warn;

#[tokio::main]
async fn main() -> loco_rs::Result<()> {
    color_eyre::install().map_err(|error| loco_rs::Error::Message(error.to_string()))?;
    dotenv()
        .map_err(|e| warn!("Error loading .env file: {}", e))
        .ok();

    cli::main::<App, Migrator>().await
}
