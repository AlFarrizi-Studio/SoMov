//! SoMov Vercel providers.rs function entrypoint.

use vercel_runtime::{Error, run, service_fn};

#[tokio::main]
async fn main() -> Result<(), Error> {
    run(service_fn(somov_runtime_vercel::providers)).await
}
