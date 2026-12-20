//! Level 2 Real-Time Zero-Allocation Guard Test (`verification-and-testing.md` §3.3).
//!
//! Uses a thread-local `CountingAlloc` that records alloc/dealloc counts without panicking
//! inside the allocator itself (avoiding recursive panic-formatting allocations).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use crossbeam_channel::unbounded;

use bp_engine::core::{OutputBackendInfo, SampleFormat, StreamSpec};
use bp_engine::output::RenderEvent;
use bp_engine::output::wasapi::session::RenderLoopState;
use bp_engine::pipeline::block::{BlockFlags, allocate_block_pool};
use bp_engine::pipeline::telemetry::AtomicTelemetry;

struct CountingAlloc;

thread_local! {
    static RT_ARMED: Cell<bool> = const { Cell::new(false) };
    static RT_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
    static RT_DEALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        RT_ARMED.with(|armed| {
            if armed.get() {
                RT_ALLOC_COUNT.with(|c| c.set(c.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        RT_ARMED.with(|armed| {
            if armed.get() {
                RT_DEALLOC_COUNT.with(|c| c.set(c.get() + 1));
            }
        });
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[test]
fn render_step_performs_zero_heap_allocations_or_deallocations() {
    let spec = StreamSpec::new(96_000, SampleFormat::I24In32, 2);
    let (mut dec, mut ren) = allocate_block_pool(spec);
    let telemetry = Arc::new(AtomicTelemetry::new());
    let (events_tx, events_rx) = unbounded::<RenderEvent>();

    let mut state = RenderLoopState::new(
        spec,
        OutputBackendInfo::MockCapture,
        480,
        96_000,
        10,
        1,
        1,
        0,
    );

    let mut period_buf = vec![0u8; 480 * spec.block_align()];
    let mut clock_pos = 0u64;

    // Pre-populate blocks across 2 tracks in `ready_rb` and recycle during loop.
    let mut total_blocks_fed = 0u64;

    // Arm RT allocator guard ONLY on this render thread right before steady-state loop.
    RT_ALLOC_COUNT.with(|c| c.set(0));
    RT_DEALLOC_COUNT.with(|c| c.set(0));
    RT_ARMED.with(|a| a.set(true));

    for period_idx in 0..600u64 {
        while let Ok(mut blk) = dec.free_rx.pop() {
            total_blocks_fed += 1;
            blk.generation = 1;
            blk.track_id = if total_blocks_fed < 20 { 1 } else { 2 };
            blk.spec = spec;
            blk.start_frame = total_blocks_fed * 1024;
            blk.frame_count = 1024;
            blk.byte_len = 1024 * spec.block_align();
            blk.flags = if period_idx == 590 {
                BlockFlags::END_OF_TRACK | BlockFlags::END_OF_QUEUE
            } else {
                BlockFlags::empty()
            };
            let _ = dec.ready_tx.push(blk);
        }

        state.fill_period_zero_alloc(480, &mut period_buf, &mut ren, &telemetry);
        clock_pos += 480;
        if period_idx < 590 {
            // Avoid channel grow outside pre-sized capacity; `publish_clock` only pushes on EOS once.
            state.publish_clock_and_check_drain(clock_pos, &telemetry, &events_tx);
        }
    }

    RT_ARMED.with(|a| a.set(false));

    let allocs = RT_ALLOC_COUNT.with(|c| c.get());
    let deallocs = RT_DEALLOC_COUNT.with(|c| c.get());

    // Clean up remaining events/blocks outside RT section.
    while events_rx.try_recv().is_ok() {}
    drop(state);

    assert_eq!(allocs, 0, "RT render loop performed heap allocations!");
    assert_eq!(deallocs, 0, "RT render loop performed heap deallocations!");
}
