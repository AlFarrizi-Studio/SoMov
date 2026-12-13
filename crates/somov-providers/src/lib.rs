//! Qobuz and Tidal provider adapters.
//!
//! M2 implements the Qobuz adapter against an experimental API.
//! M3 adds the Tidal catalogue adapter (Client Credentials, official API v2).
//! Tidal playback remains hard-disabled.

mod monotonic;
pub mod qobuz;
pub mod tidal;
pub mod traits;

pub use qobuz::{
    MAX_QOBUZ_SEARCH_LIMIT, QobuzProvider, QobuzProviderConfig, quality_result_for_stream,
};
pub use tidal::{
    MAX_TIDAL_SEARCH_LIMIT, TidalCataloguePage, TidalCatalogueQuality, TidalCatalogueTrack,
    TidalProvider, TidalProviderConfig,
};
pub use traits::AudioProvider;
