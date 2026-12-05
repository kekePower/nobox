//! Replay deterministic layouts in release mode. --rectangles prints the
//! chosen rectangles for an exact comparison between two builds.
use std::{hint::black_box, time::Instant};

use nobox_core::{Geometry, Size, smart_placement};

fn replay(label: &str, bounds: Geometry, sizes: &[Size], rectangles: bool) {
    let start = Instant::now();
    for center in [false, true] {
        let mut occupied = Vec::new();
        for size in sizes {
            let placed = smart_placement(*size, bounds, black_box(&occupied), center);
            if rectangles {
                println!("{label} {center} {placed:?}");
            }
            occupied.push(placed);
        }
        black_box(occupied);
    }
    if !rectangles {
        println!(
            "{label}\t{} placements\t{:?}",
            sizes.len() * 2,
            start.elapsed()
        );
    }
}

fn main() {
    let rectangles = std::env::args().nth(1).as_deref() == Some("--rectangles");
    replay(
        "uniform",
        Geometry::new(0, 0, 1280, 800),
        &[Size::new(240, 140); 200],
        rectangles,
    );
    let sizes: Vec<_> = (0..64)
        .map(|i| Size::new(180 + (i * 43) % 310, 120 + (i * 71) % 240))
        .collect();
    replay(
        "mixed",
        Geometry::new(-512, 32, 1280, 800),
        &sizes,
        rectangles,
    );
}
