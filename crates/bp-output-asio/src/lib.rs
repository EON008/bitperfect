//! Clean-room Windows COM ASIO output backend (`IASIO` on COM STA + zero-alloc `bufferSwitch`).

pub mod backend;
pub mod com;
pub mod planar;
pub mod session;

pub use backend::{
    AsioDriverRegistryEntry, AsioOutput, ComStaGuard, enumerate_asio_registry_drivers,
};
pub use planar::{AsioSampleType, deinterleave_block_to_asio_planes};
pub use session::AsioSession;
