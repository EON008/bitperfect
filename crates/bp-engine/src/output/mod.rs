//! Audio output backend abstractions and Windows WASAPI Exclusive/Shared driver.

pub mod traits;
#[cfg(windows)]
pub mod wasapi;

pub use traits::{
    AudioOutput, DeviceEvent, NegotiatedFormat, OutputSession, RenderCommand, RenderEvent,
    SessionConfig,
};
