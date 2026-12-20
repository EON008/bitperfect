//! Real-time audio pipeline modules (`AudioBlock` dual-SPSC pool, Control/Decode threads,
//! atomic telemetry).

pub mod block;
pub mod control_thread;
pub mod decode_thread;
pub mod telemetry;

pub use block::{
    AUDIO_BLOCK_CAPACITY_BYTES, AudioBlock, BlockFlags, DecodeChannels, RenderChannels,
    StreamPositionMap, TOTAL_POOL_BLOCKS, allocate_block_pool,
};
pub use control_thread::{AudioEngine, EngineHandle};
pub use telemetry::AtomicTelemetry;
