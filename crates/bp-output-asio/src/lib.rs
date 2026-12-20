//! Optional GPLv3-compatible Steinberg ASIO output backend (`--features asio-sdk`).

pub mod backend;
pub mod planar;

pub use backend::{
    AsioDriverRegistryEntry, AsioOutput, ComStaGuard, enumerate_asio_registry_drivers,
};
pub use planar::{AsioSampleType, deinterleave_block_to_asio_planes};

