//! Seam A: the IO callback must never touch the heap.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use aurion_dsp::virtualizer::HrirSet;
use aurion_dsp::{Chain, ChainSettings};
use aurion_tap::render::{InputBuffer, OutputBuffer, Renderer};

struct Counting;
static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn rendering_with_every_effect_and_a_settings_change_does_not_allocate() {
    let sr = 48_000.0;
    let (mut r, mut tx) = Renderer::new(Chain::new(sr, &HrirSet::spherical_head(sr)), 512);
    let frames = 1000; // deliberately not a multiple of the chunk or FFT partition
    let input: Vec<f32> = (0..frames * 2)
        .map(|i| (i as f32 * 0.03).sin() * 0.4)
        .collect();
    let mut output = vec![0.0f32; frames * 2];
    let everything = ChainSettings {
        eq_enabled: true,
        bass_db: 6.0,
        virtualizer_enabled: true,
        width: 1.3,
        ambience_enabled: true,
        night_mode: true,
        boost_db: 6.0,
        ..Default::default()
    };

    COUNTING.store(true, Ordering::SeqCst);
    for round in 0..20 {
        if round == 5 {
            tx.push(everything).unwrap();
        }
        r.render(
            &[InputBuffer {
                data: &input,
                channels: 2,
            }],
            &mut [OutputBuffer {
                data: &mut output,
                channels: 2,
            }],
        );
    }
    COUNTING.store(false, Ordering::SeqCst);

    assert_eq!(
        ALLOCATIONS.load(Ordering::SeqCst),
        0,
        "heap allocations inside render()"
    );
}
