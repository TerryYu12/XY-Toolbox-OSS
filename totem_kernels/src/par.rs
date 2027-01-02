//! Threads on native builds, plain calls on WebAssembly. Results never depend on the split.

#[cfg(not(target_arch = "wasm32"))]
pub fn join<A: Send, B: Send>(a: impl FnOnce() -> A, b: impl FnOnce() -> B + Send) -> (A, B) {
    std::thread::scope(|s| {
        let b = s.spawn(b);
        (a(), b.join().unwrap())
    })
}

#[cfg(target_arch = "wasm32")]
pub fn join<A, B>(a: impl FnOnce() -> A, b: impl FnOnce() -> B) -> (A, B) {
    (a(), b())
}

/// Run `f(first_row, rows)` over blocks of whole rows.
#[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
pub fn rows<T: Send>(out: &mut [T], gw: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        let block = (out.len() / gw).div_ceil(n).max(1);
        if n > 1 && out.len() > 1 << 16 {
            return std::thread::scope(|s| {
                for (k, part) in out.chunks_mut(block * gw).enumerate() {
                    let f = &f;
                    s.spawn(move || f(k * block, part));
                }
            });
        }
    }
    f(0, out)
}

/// `f(0..n)` in order.
pub fn map<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Few workers: each layer needs a field of its own
        use std::sync::{atomic::{AtomicUsize, Ordering::Relaxed}, Mutex};
        let (next, out) = (AtomicUsize::new(0), Mutex::new((0..n).map(|_| None).collect::<Vec<_>>()));
        std::thread::scope(|s| {
            for _ in 0..n.min(4) {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= n {
                        break;
                    }
                    let v = f(i);
                    out.lock().unwrap()[i] = Some(v);
                });
            }
        });
        out.into_inner().unwrap().into_iter().flatten().collect()
    }
    #[cfg(target_arch = "wasm32")]
    (0..n).map(f).collect()
}
