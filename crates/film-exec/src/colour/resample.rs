//! Resampling: one coordinate mapping, and a kernel chosen from the scale ratio.
//!
//! SPEC C14 puts resampling quality on film-lang rather than leaving it to a
//! codec, which means this code is now load-bearing for every frame the
//! compositor produces and there is no longer an oracle behind it. So the design
//! is deliberately the smallest thing that can be wrong in only one way at a
//! time:
//!
//! * **One mapping.** [`source_coordinate`] is the only place a destination
//!   index becomes a source position, and both kernels are expressed in terms of
//!   the source coordinate rather than in terms of a scale factor. There is no
//!   second downsampler to disagree with the first — a magnifier and a minifier
//!   that each computed their own pixel centres would disagree by a quarter of a
//!   pixel at every ratio, which is invisible until somebody compares two frames.
//! * **One kernel choice, made from the ratio.** [`kernel_for`] looks only at
//!   whether the destination is shorter or longer than the source.
//! * **Pixel centres, clamped to the domain.** Edges are where resampling code
//!   is wrong in a way that matters: a clamp that is off by one pixel is a
//!   visible border, and a coordinate that is off by a quarter of a pixel is a
//!   half-pixel shift of the whole image. Both are pinned by the reference
//!   frames, not by inspection.

use super::matrix::ChromaSiting;

/// Which filter reconstructs a source sample between mapped coordinates.
///
/// Not a tuning knob. This is the one choice with a correctness consequence:
/// minifying with a kernel that ignores how much of the source a destination
/// pixel covers is aliasing, and aliasing on a downscale is the difference
/// between a smooth preview and a shimmering one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    /// Interpolate between the two nearest source samples.
    ///
    /// Correct when magnifying, and the identity when the two lengths are equal.
    Bilinear,
    /// Average over the whole stretch of source the destination pixel covers.
    ///
    /// Correct when minifying. It is the only one of the two that is stable when
    /// the destination pixel is wider than the source, which is the only case
    /// where sampling two points can miss a feature entirely.
    Area,
}

/// The kernel for a scale between two lengths.
///
/// Equal lengths resolve to [`Kernel::Bilinear`], which is the exact identity
/// there, so identity needs no third variant and no special case: the ratio is
/// one, every coordinate is an integer, and every weight on the neighbour is
/// zero.
pub fn kernel_for(src_len: u32, dst_len: u32) -> Kernel {
    if dst_len < src_len {
        Kernel::Area
    } else {
        Kernel::Bilinear
    }
}

/// The centre of the source sample under one destination index.
///
/// Pixel centres, not pixel corners: destination index `i` covers source
/// interval `[i, i + 1)`, whose centre is `i + 0.5`, and the same for the
/// source, so the source coordinate is `(i + 0.5) * src / dst - 0.5`.
///
/// The `- 0.5` is what makes a unit scale an exact identity, because it cancels
/// the `+ 0.5` at equal lengths. Mapping corners instead — `i * src / dst` —
/// would shift every image half a pixel, and would make a unit scale land on
/// `i + 0.5`, so that a "no-op" scale resampled everything by one sample.
pub fn source_coordinate(dst_index: u32, src_len: u32, dst_len: u32) -> f32 {
    (dst_index as f32 + 0.5) * src_len as f32 / dst_len as f32 - 0.5
}

/// One destination coordinate resolved against a source row.
///
/// This is [`bilinear_sample`] with the row's *values* left out: the clamp, the
/// floor, the two indices and the weight between them are functions of the
/// coordinate and the row's length alone, so three channels reading one source
/// position resolve it once and then differ only in what they load.
///
/// Public because `geom`'s sampler has that same three-channel shape and has to
/// agree with this to the last bit. Keeping the resolution here rather than
/// beside the sampler is what makes that agreement structural instead of a
/// promise: there is one definition of where a bilinear pixel centre is, and
/// `bilinear_sample` is itself written in terms of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BilinearAddress {
    lower_index: usize,
    upper_index: usize,
    fraction: f32,
}

impl BilinearAddress {
    /// Resolve `coordinate` against a row of `len` samples.
    ///
    /// A zero-length row resolves to indices that address nothing, so a caller
    /// must check the row is non-empty first — which is the check
    /// [`bilinear_sample`] makes before resolving at all, and the one
    /// `geom`'s sampler makes in its own guard.
    pub fn resolve(coordinate: f32, len: usize) -> BilinearAddress {
        let last = len.wrapping_sub(1) as f32;
        let coordinate = coordinate.clamp(0.0, last);
        let lower = coordinate.floor();
        BilinearAddress {
            lower_index: lower as usize,
            upper_index: ((lower + 1.0).min(last)) as usize,
            fraction: coordinate - lower,
        }
    }

    /// The value at this position, read out of `row`.
    ///
    /// The same two loads and the same lerp in the same order as
    /// [`bilinear_sample`], on an already-resolved position.
    #[inline]
    pub fn lerp_from(self, row: &[f32]) -> f32 {
        self.lerp(row[self.lower_index], row[self.upper_index])
    }

    /// The value at this position, from the row's two neighbouring samples.
    #[inline]
    fn lerp(self, low: f32, high: f32) -> f32 {
        low + self.fraction * (high - low)
    }
}

/// One interpolated sample at a source coordinate.
///
/// Clamps the coordinate to the source domain, not the indices: clamping the
/// indices would let the weight on the out-of-range neighbour stay non-zero and
/// darken the border, where clamping the coordinate drops that weight to zero and
/// holds the edge value. The two differ by a fraction of a code on the first and
/// last pixel of every row, and a bright line along one edge.
///
/// The lerp is written as `low + fraction * (high - low)` rather than as a
/// weighted sum so that a zero fraction returns `low` bit for bit, which is what
/// makes a unit scale exactly the identity rather than exactly-nearly it.
///
/// The upper bound of the coordinate clamp is **not** independently observable,
/// which is worth knowing before anyone edits it: the [`min`] on the upper index
/// already pins that index to `last`, so a coordinate above `last` yields
/// `lower == upper == last` and the difference term vanishes. Mutation testing
/// confirmed it — widening this clamp to `src.len()` turns nothing red. The
/// clamp stays because it is where a reader looks for the edge policy, and
/// because the *lower* bound genuinely is load-bearing; the invariant that a
/// coordinate may not exceed `last` is enforced by the index, not by the clamp.
pub fn bilinear_sample(src: &[f32], coordinate: f32) -> f32 {
    if src.is_empty() {
        return 0.0;
    }
    BilinearAddress::resolve(coordinate, src.len()).lerp_from(src)
}

/// The mean of the source over the half-open interval `[low, high)`.
///
/// The source is reconstructed as piecewise constant, sample `j` covering
/// `[j, j + 1)`, and the mean is the overlap-weighted sum over the samples the
/// interval touches. Clamps to the source domain first, so a destination pixel
/// that reaches past the last sample averages what exists rather than reading out
/// of bounds or folding in a phantom zero — the same border argument as
/// [`bilinear_sample`].
///
/// `overlap.max(0.0)` is likewise not load-bearing: the loop bounds guarantee
/// `index < high` and `low <= index + 1`, so the overlap is never negative. It
/// is kept because an unguarded subtraction of two derived bounds is the sort of
/// thing a later edit to those bounds turns into a silent negative weight, and
/// mutation testing cannot help there — there is no input that distinguishes it.
///
/// The weighted sum starts from `+0.0`, so a result that is exactly zero comes
/// back positive whatever the sign of the sample that produced it. Signed zero is
/// not a distinct colour — it compares equal to zero, and both kernels drop the
/// sign the same way — so it is stated here rather than papered over with a
/// special case that would make the two kernels disagree about it.
pub fn area_sample(src: &[f32], low: f32, high: f32) -> f32 {
    let length = src.len() as f32;
    let low = low.clamp(0.0, length);
    let high = high.clamp(low, length);
    let span = high - low;
    if span <= 0.0 {
        return 0.0;
    }
    let first = low.floor() as usize;
    let last = (high.ceil() as usize).min(src.len());
    let mut weighted = 0.0f32;
    for (index, value) in src.iter().enumerate().take(last).skip(first) {
        let start = index as f32;
        let overlap = (start + 1.0).min(high) - start.max(low);
        weighted += overlap.max(0.0) * value;
    }
    weighted / span
}

/// Resample one row to `dst_len` samples, choosing the kernel from the ratio.
///
/// The kernel choice is not a parameter because a caller that could pass one
/// would eventually pass the wrong one for a length, and the resulting error
/// would look like a kernel bug rather than a wiring bug.
pub fn resample_row(src: &[f32], dst_len: u32) -> Vec<f32> {
    let src_len = src.len() as u32;
    let kernel = kernel_for(src_len, dst_len);
    (0..dst_len)
        .map(|index| match kernel {
            Kernel::Bilinear => bilinear_sample(src, source_coordinate(index, src_len, dst_len)),
            Kernel::Area => {
                let ratio = src_len as f32 / dst_len as f32;
                area_sample(src, index as f32 * ratio, (index + 1) as f32 * ratio)
            }
        })
        .collect()
}

/// Resample a whole plane, with the kernel chosen per axis.
///
/// Separable: one pass per axis, each through [`resample_row`], so the vertical
/// pass cannot develop its own rounding and the two axes cannot disagree about
/// where a pixel centre is. The columns are gathered by transposing in and back
/// out, which costs one buffer and keeps a single sampler on both axes instead of
/// a strided twin of it.
pub fn resample_plane(
    src: &[f32],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
) -> Vec<f32> {
    let source_width = src_width as usize;
    let mut wide = Vec::with_capacity(dst_width as usize * src_height as usize);
    for y in 0..src_height as usize {
        let row = &src[y * source_width..(y + 1) * source_width];
        wide.extend_from_slice(&resample_row(row, dst_width));
    }

    // Transposing wide gives one row per *column* of wide, each of length
    // src_height, so the vertical pass resamples along y and not along x again.
    let columns = transpose(&wide, dst_width, src_height);
    let mut tall = Vec::with_capacity(dst_width as usize * dst_height as usize);
    for x in 0..dst_width as usize {
        let column = &columns[x * src_height as usize..(x + 1) * src_height as usize];
        tall.extend_from_slice(&resample_row(column, dst_height));
    }

    // Transposing back with the dimensions the other way round lands the rows in
    // destination order, so the result is already row-major and needs no
    // repacking. `transpose` gathers a row-major `w * h` buffer into `w` rows of
    // `h`, so the inverse call is the one that takes the shape it produced.
    transpose(&tall, dst_height, dst_width)
}

/// Gather a row-major plane into one row per column.
///
/// Reads a row-major `height` rows of `width` and returns `width` rows of
/// `height`, row `r` being source column `r`. Its own inverse once the two
/// dimensions are passed the other way round, which is what lets
/// [`resample_plane`] reuse one row sampler on both axes instead of writing a
/// strided twin of it.
fn transpose(src: &[f32], width: u32, height: u32) -> Vec<f32> {
    let (width, height) = (width as usize, height as usize);
    let mut out = vec![0.0f32; width * height];
    for y in 0..height {
        for x in 0..width {
            out[x * height + y] = src[y * width + x];
        }
    }
    out
}

/// Place a horizontally subsampled chroma row onto the full-chroma grid.
///
/// This is the one function in the compositor where a chroma sample is not at an
/// integer position, and it exists because [`ChromaSiting`] has to be observable
/// somewhere. Per SPEC C15 it is a *boundary* operation and not a decoder: it
/// takes one already-decoded chroma row plus the convention that says where those
/// samples sit, and returns the full-chroma row the compositor is allowed to see.
///
/// Destination column `x` has its centre at luma position `x + 0.5`; chroma sample
/// `j` has its centre at `j * factor + offset + 0.5`. The `+ 0.5` on both sides
/// cancels, leaving `(x - offset) / factor`. So the siting offset does not move
/// the picture by half a luma sample, it moves it by half a luma sample *divided
/// by the subsampling factor* — a quarter of a sample at 4:2:2, which is why the
/// mistake is easy to make and hard to see.
///
/// The kernel is always bilinear because a subsampled plane is only ever being
/// widened here; a narrowing pass is a resample and belongs to
/// [`resample_row`].
pub fn upconvert_chroma_row(
    src: &[f32],
    factor: u32,
    dst_len: u32,
    siting: ChromaSiting,
) -> Vec<f32> {
    debug_assert!(
        dst_len as usize >= src.len(),
        "chroma upconversion widens; a narrowing pass is a resample"
    );
    let factor = factor as f32;
    (0..dst_len)
        .map(|x| bilinear_sample(src, (x as f32 - siting.offset()) / factor))
        .collect()
}
