//! One frame, split across cores by row band.
//!
//! # The whole argument
//!
//! Compositing one row of a frame reads that row and writes that row. Nothing
//! outside a row is read, nothing is accumulated across rows, and no two rows
//! write the same byte. A worker handed rows `a..b` therefore computes exactly
//! what the sequential loop computes for those rows — the same arithmetic on the
//! same inputs, in the same order — and a parallel frame is a set of disjoint
//! sequential frames, not a decomposition of one.
//!
//! The write boundary is the same argument for the same reason: encoding one row
//! reads that row's three working samples and writes that row's three plane
//! samples. So there is one [`Threads`], one [`map_bands`], one split, and one
//! [`MIN_ROWS_PER_BAND`] across the whole of a frame — never a second
//! implementation that could drift from the first.
//!
//! This is why there is no tolerance anywhere in this module and no comparison
//! test anywhere in this crate that uses one. There is nothing to be close to.
//! The one arithmetic that *is* a reduction is the covered-pixel count, and it is
//! a sum of `u64` over disjoint bands, which is exact and order-independent.
//!
//! # What this is not
//!
//! * **Not a frame pool.** A worker writes into the caller's frame. Handing each
//!   worker its own copy of the frame and merging afterwards would be a
//!   reduction over pixels, would cost `O(threads)` the memory that SPEC §2.1
//!   pins to `O(layers)`, and would make the answer depend on the merge order.
//! * **Not parallelism across frames.** Decoders are sequenced subprocesses with
//!   bounded backlogs; pulling several frames at once would spend the memory
//!   contract to buy wall clock and would move peak memory with the number of
//!   frames in flight. Per-row within one frame is the whole design.
//!
//! # Why a scope rather than a pool
//!
//! [`std::thread::scope`] joins every thread it spawned before it returns, and
//! joins them on the way out of a panic as well. That is the whole of "threads
//! must not outlive a render": a frame that fails half way through cannot leave a
//! worker writing into a canvas the caller has already been handed back, because
//! the caller does not get the canvas back until the workers are gone. A
//! hand-rolled pool would have to re-establish that property on every path out of
//! the frame loop, and a detached thread is exactly the defect that is easy to
//! add and invisible until a render fails on a machine with more than one core.
//!
//! No pool crate is needed, and none is used: the work per frame is a few hundred
//! microseconds of arithmetic against tens of microseconds of thread creation, so
//! the amortisation a pool exists for is not the thing in the way.

use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The fewest rows a worker is given.
///
/// **Where the sequential line sits.** A frame shorter than this stays on one
/// thread, and so does any band that would be thinner than this. Spawning a
/// thread costs tens of microseconds — the create, the join, and the two scopes'
/// worth of bookkeeping — while one row of a delivery frame is tens of
/// microseconds of real arithmetic in the other direction, so a band that is a
/// handful of rows tall spends its whole life waiting for a thread that had to be
/// created for it. The line is a property of the *machine's* thread cost, not of
/// the compositor's arithmetic, and it is therefore measured rather than assumed:
/// see the threshold sweep in `examples/throughput.rs`, which renders the same
/// work at each height and reports where the parallel path stops winning.
pub const MIN_ROWS_PER_BAND: u32 = 8;

/// Workers currently inside [`map_bands`], this thread included.
///
/// Exists so "no worker outlives a render" is observable rather than asserted:
/// [`live_workers`] is zero whenever no frame is being composited, and the test
/// that pins the failed-render case reads it after the render has returned.
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// A count held for as long as a worker is inside [`map_bands`].
struct Live;

impl Live {
    fn enter() -> Live {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Live
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How many row-band workers are running right now.
pub fn live_workers() -> usize {
    LIVE.load(Ordering::SeqCst)
}

/// How many workers composite one frame.
///
/// A value rather than a bare `usize` so that "no workers" cannot be spelled: a
/// thread count of zero is not a configuration, it is an arithmetic mistake with a
/// silent failure — every frame would render as an untouched black canvas — and
/// [`Threads::new`] refuses it rather than letting a caller carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Threads(NonZeroUsize);

impl Threads {
    /// One worker: the sequential path, bit-for-bit the one before this existed.
    pub fn one() -> Threads {
        Threads(NonZeroUsize::new(1).expect("one is not zero"))
    }

    /// What this machine can run at once, which is the default.
    ///
    /// `available_parallelism` and not the core count, because that is the
    /// number the operating system actually schedules, and because a render is
    /// usually sharing the machine with a decoder subprocess that has no opinion
    /// about hyper-threading.
    pub fn available() -> Threads {
        let count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);
        Threads(NonZeroUsize::new(count).expect("a clamped count is not zero"))
    }

    /// `workers`, or `None` for zero.
    pub fn new(workers: usize) -> Option<Threads> {
        NonZeroUsize::new(workers).map(Threads)
    }

    /// The count as it was asked for.
    pub fn get(self) -> usize {
        self.0.get()
    }

    /// How many bands `rows` rows are split into: at least one, at most
    /// `self`, and never a band thinner than [`MIN_ROWS_PER_BAND`].
    pub fn bands(self, rows: u32) -> usize {
        let fits = (rows / MIN_ROWS_PER_BAND) as usize;
        fits.clamp(1, self.get())
    }

    /// `rows` cut into [`Threads::bands`] contiguous ranges, as equal as they
    /// can be.
    ///
    /// Contiguous rather than interleaved, because a worker walks its own rows
    /// once and a strided assignment would turn one sequential write per row into
    /// one write per pixel against a different cache line each time. The
    /// remainder goes to the first bands, so no band is empty and the last one is
    /// never the one that pays for the rounding.
    pub fn rows(self, rows: u32) -> Vec<Range<u32>> {
        let bands = self.bands(rows) as u32;
        let short = rows / bands;
        let tall = rows % bands;
        let mut out = Vec::with_capacity(bands as usize);
        let mut start = 0;
        for index in 0..bands {
            let height = short + u32::from(index < tall);
            out.push(start..start + height);
            start += height;
        }
        out
    }
}

impl Default for Threads {
    /// The machine's own count, so a caller that never asks gets the parallel
    /// path and a caller that asks for one gets [`Threads::one`].
    fn default() -> Threads {
        Threads::available()
    }
}

/// Call `body` once per item: on this thread for the first, and on one scoped
/// thread for each of the rest. The results come back in **item order**.
///
/// Item order rather than completion order, because the one caller that reduces
/// over its bands reduces integers and would not care, and a result vector whose
/// order depended on which worker finished first would be a thing to reason about
/// for no gain. The first item runs here rather than on a worker so that a single
/// band costs no thread at all — which is what makes the sequential path this
/// same call with a longer list.
pub fn map_bands<T, R, F>(items: Vec<T>, body: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    let mut items = items.into_iter();
    let Some(first) = items.next() else {
        return Vec::new();
    };
    let rest: Vec<T> = items.collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = rest
            .into_iter()
            .map(|item| {
                let body = &body;
                scope.spawn(move || {
                    let _worker = Live::enter();
                    body(item)
                })
            })
            .collect();
        let _worker = Live::enter();
        let mut out = Vec::with_capacity(handles.len() + 1);
        out.push(body(first));
        for handle in handles {
            // A band that panicked re-panics here, after every other band has
            // been joined: the scope has already run its own joins on the way
            // out, so nothing is still writing when this panic lands.
            out.push(handle.join().expect("a row band completed"));
        }
        out
    })
}

/// `values` cut into one disjoint slice per row range, in the same order.
///
/// The disjointness is the contract: it is what makes the slices safe to hand to
/// different threads without a lock, and it is what `split_at_mut` gives here and
/// nowhere else.
pub fn split_rows<'a, T>(values: &'a mut [T], rows: &[Range<u32>], width: u32) -> Vec<&'a mut [T]> {
    let width = width as usize;
    let mut rest = values;
    let mut out = Vec::with_capacity(rows.len());
    for range in rows {
        let count = range.len() as usize * width;
        let (head, tail) = rest.split_at_mut(count);
        out.push(head);
        rest = tail;
    }
    out
}
