//! Which layers are alive at a frame, decided by advancing a cursor.
//!
//! SPEC §6 asks for `O(1)` amortised, and this is the mechanism. Every layer
//! becomes two events — alive from `at`, dead at `at + len` — and the events are
//! sorted once by start frame. Walking frames in ascending order, the cursor
//! fires only the events it passes, so nothing is ever re-examined: the cost of a
//! frame is the cost of the events on it, plus the cost of reading the live set
//! out.
//!
//! **Where the honest complexity line is.** SPEC §6's "O(1) amortised" is true of
//! the *event bookkeeping*: total work over a film is `O(events)`, independent of
//! how long the film is. Reading the active set out is inherently `O(live)`,
//! because the compositor has to touch every live layer anyway — a layer nobody
//! looks at is not composited. So the per-frame cost is `O(live + events on this
//! frame)`, which is `O(layers alive)`, never `O(layers in the film)`. The old
//! implementation's cost was `O(all layers)` on *every* frame, and that is the
//! difference this makes.

use film_ir::Frame;

use crate::plan::Plan;

/// When one layer is on screen. Half-open: alive on `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Index into [`Plan::layers`].
    pub layer: usize,
    pub start: Frame,
    pub end: Frame,
    pub z: u32,
}

/// The event table: every layer's span, and a start-sorted index over it.
#[derive(Debug, Clone)]
pub struct Schedule {
    spans: Vec<Span>,
    /// `spans` indices ordered by `(start, z)`.
    starts: Vec<usize>,
}

impl Schedule {
    /// Build the table. `O(layers log layers)` once, at plan time.
    pub fn new(plan: &Plan) -> Schedule {
        let spans: Vec<Span> = plan
            .layers
            .iter()
            .map(|l| Span {
                layer: l.index,
                start: l.at,
                end: l.end(),
                z: l.z,
            })
            .collect();
        let mut starts: Vec<usize> = (0..spans.len()).collect();
        starts.sort_by_key(|i| (spans[*i].start, spans[*i].z));
        Schedule { spans, starts }
    }

    /// Every span, in layer order.
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// One span, by layer index.
    pub fn span(&self, layer: usize) -> Option<Span> {
        self.spans.get(layer).copied()
    }

    /// A cursor, positioned before frame zero.
    pub fn active(&self) -> Active {
        Active::new()
    }

    /// The layers alive at one frame, without a cursor.
    ///
    /// A convenience for reports and tests. It scans, so nothing on the render
    /// path may use it.
    pub fn layers_at(&self, frame: Frame) -> Vec<usize> {
        let mut live: Vec<usize> = self
            .spans
            .iter()
            .filter(|s| frame >= s.start && frame < s.end)
            .map(|s| s.layer)
            .collect();
        live.sort_by_key(|l| (self.spans[*l].z, self.spans[*l].layer));
        live
    }
}

/// A cursor over a [`Schedule`] that only ever moves forward.
///
/// Owns no borrow of the schedule: the table is handed in at each step, so the
/// render loop can hold both in one struct without a self-reference.
#[derive(Debug, Default)]
pub struct Active {
    /// Live layers, ascending `z`, so index 0 is painted first.
    live: Vec<usize>,
    /// How far through the schedule's start order this cursor has fired.
    next_start: usize,
    /// The frame this cursor has advanced to, for the record.
    at: Frame,
}

impl Active {
    /// A cursor positioned before frame zero.
    pub fn new() -> Active {
        Active::default()
    }

    /// Advance to `frame` and read the live set.
    ///
    /// Must be called with non-decreasing frames; a backwards call returns an
    /// empty set and leaves the cursor where it was, because a cursor that
    /// quietly rewound would be a scheduler that could disagree with itself
    /// depending on the order it was asked in. The render path never does this:
    /// frames only advance.
    pub fn advance_to(&mut self, schedule: &Schedule, frame: Frame) -> &[usize] {
        if frame < self.at {
            return &[];
        }
        // Retire first, so a layer whose span is empty never enters and leaves
        // `live` in the same step.
        self.live.retain(|layer| frame < schedule.spans[*layer].end);

        while self.next_start < schedule.starts.len()
            && schedule.spans[schedule.starts[self.next_start]].start <= frame
        {
            let span = schedule.spans[schedule.starts[self.next_start]];
            self.next_start += 1;
            if span.end <= frame {
                // A zero-length or already-finished layer: retired above, never
                // live. Entering it would put a layer in the set that no frame can
                // ever be inside.
                continue;
            }
            // Ordered by `(z, layer)`, and the tie-break is load-bearing: two clips
            // on the same track have the same `z`, and inserting a later-starting
            // clip *before* an earlier one would put the paint order backwards
            // within a track. `(z, layer)` is also exactly the key order of
            // `starts`, so the live set is ordered the same way as the event table
            // and as `layers_at`'s scan.
            let key = (span.z, span.layer);
            let at = self.live.partition_point(|layer| {
                let s = schedule.spans[*layer];
                (s.z, s.layer) <= key
            });
            self.live.insert(at, span.layer);
        }
        self.at = frame;
        &self.live
    }

    /// The live set as it stands, without advancing.
    pub fn layers(&self) -> &[usize] {
        &self.live
    }

    /// The frame this cursor is positioned at.
    pub fn frame(&self) -> Frame {
        self.at
    }

    /// How many events have fired. Monotone: the evidence that the cursor does not
    /// rescan.
    pub fn events_fired(&self) -> usize {
        self.next_start
    }
}
