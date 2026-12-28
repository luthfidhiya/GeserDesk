// SPDX-License-Identifier: GPL-3.0-or-later
//! Screen colours (BGRx) to what encoders take: NV12, BT.709, 16 to 235.
//!
//! GStreamer's own converter can do this too, but took ten times as long, which was
//! most of the work of showing a screen.

/// `size` is that of `from`; an odd last column or row is left out.
pub fn to_nv12(from: &[u8], size: (usize, usize), to: &mut Vec<u8>) {
    let (w, h) = (size.0 & !1, size.1 & !1);
    to.resize(w * h * 3 / 2, 0);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has just said it knows these instructions.
        unsafe { with_avx2(from, size.0, (w, h), to) };
        return;
    }
    convert(from, size.0, (w, h), to);
}

/// Sixteen pixels at a time, for processors that can. Within 1 of [`convert`], which
/// adds four pixels up where this takes their average.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn with_avx2(from: &[u8], stride: usize, (w, h): (usize, usize), to: &mut [u8]) {
    use std::arch::x86_64::*;

    assert!(from.len() >= stride * h * 4 && stride >= w && to.len() >= w * h * 3 / 2);
    // What is left at the right when the width is no multiple of 16.
    let whole = w & !15;
    let (luma, chroma) = to.split_at_mut(w * h);

    let ones = _mm256_set1_epi8(-128);
    // 16 blue + 157 green + 47 red. Pixels are made signed first, as 157 needs the
    // unsigned side; the 128 * 220 that takes away is put back with the rounding.
    let weights = _mm256_set1_epi32(i32::from_le_bytes([16, 157, 47, 0]));
    let back = _mm256_set1_epi16(128 * 220 + 128);
    let foot = _mm256_set1_epi16(16);
    let cb = _mm256_set1_epi32(i32::from_le_bytes([112, -86i8 as u8, -26i8 as u8, 0]));
    let cr = _mm256_set1_epi32(i32::from_le_bytes([-10i8 as u8, -102i8 as u8, 112, 0]));
    let middle = _mm256_set1_epi16((128 << 8 | 128) as u16 as i16);
    // Packing works on the two halves of a register apart; this puts them in order.
    let order = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);

    for y in (0..h).step_by(2) {
        for x in (0..whole).step_by(16) {
            // SAFETY: rows `y` and `y + 1` and columns up to `x + 15` are inside, by the
            // assertion above; none of these loads and stores needs an aligned address.
            unsafe {
                let at = |row: usize, x: usize| {
                    _mm256_loadu_si256(from.as_ptr().add((row * stride + x) * 4).cast())
                };
                let rows = [[at(y, x), at(y, x + 8)], [at(y + 1, x), at(y + 1, x + 8)]];
                for (i, [a, b]) in rows.into_iter().enumerate() {
                    let sum = |p| _mm256_maddubs_epi16(weights, _mm256_xor_si256(p, ones));
                    let sums = _mm256_hadd_epi16(sum(a), sum(b));
                    // Pixels 0-3, 8-11, 4-7, 12-15.
                    let bright = _mm256_srli_epi16::<8>(_mm256_add_epi16(sums, back));
                    let bright = _mm256_add_epi16(bright, foot);
                    let bytes = _mm256_permutevar8x32_epi32(
                        _mm256_packus_epi16(bright, bright),
                        _mm256_setr_epi32(0, 4, 1, 5, 0, 4, 1, 5),
                    );
                    let bytes = _mm256_castsi256_si128(bytes);
                    _mm_storeu_si128(luma.as_mut_ptr().add((y + i) * w + x).cast(), bytes);
                }

                // Two rows into one, then two columns into one.
                let a = _mm256_avg_epu8(rows[0][0], rows[1][0]);
                let b = _mm256_avg_epu8(rows[0][1], rows[1][1]);
                let (a, b) = (_mm256_castsi256_ps(a), _mm256_castsi256_ps(b));
                let left = _mm256_castps_si256(_mm256_shuffle_ps::<0b10_00_10_00>(a, b));
                let right = _mm256_castps_si256(_mm256_shuffle_ps::<0b11_01_11_01>(a, b));
                let four = _mm256_avg_epu8(left, right);
                let both = _mm256_hadd_epi16(
                    _mm256_maddubs_epi16(four, cb),
                    _mm256_maddubs_epi16(four, cr),
                );
                // Four Cb, then four Cr, in each half, of pixels 0 1 4 5 and 2 3 6 7.
                let both = _mm256_srli_epi16::<8>(_mm256_add_epi16(both, middle));
                let pairs = _mm256_or_si256(
                    _mm256_unpacklo_epi64(both, _mm256_setzero_si256()),
                    _mm256_slli_epi16::<8>(_mm256_unpackhi_epi64(both, _mm256_setzero_si256())),
                );
                // Pairs of two pixels: 0 1, 4 5, -, -, 2 3, 6 7, -, -.
                let pairs = _mm256_permutevar8x32_epi32(pairs, order);
                _mm_storeu_si128(
                    chroma.as_mut_ptr().add(y / 2 * w + x).cast(),
                    _mm256_castsi256_si128(pairs),
                );
            }
        }
    }

    if whole < w {
        for y in (0..h).step_by(2) {
            let rows = &from[(y * stride + whole) * 4..];
            let (top, bottom) = (
                &rows[..(w - whole) * 4],
                &rows[stride * 4..][..(w - whole) * 4],
            );
            brightness(top, &mut luma[y * w + whole..][..w - whole]);
            brightness(bottom, &mut luma[(y + 1) * w + whole..][..w - whole]);
            colour(top, bottom, &mut chroma[y / 2 * w + whole..][..w - whole]);
        }
    }
}

fn convert(from: &[u8], stride: usize, (w, h): (usize, usize), to: &mut [u8]) {
    if w == 0 || h == 0 {
        return;
    }
    let (luma, chroma) = to.split_at_mut(w * h);
    let rows = from.chunks_exact(stride * 4 * 2);
    let lumas = luma.chunks_exact_mut(w * 2);
    let chromas = chroma.chunks_exact_mut(w);
    for ((rows, lumas), chroma) in rows.zip(lumas).zip(chromas) {
        let (top, bottom) = rows.split_at(stride * 4);
        let (top, bottom) = (&top[..w * 4], &bottom[..w * 4]);
        let (upper, lower) = lumas.split_at_mut(w);
        brightness(top, upper);
        brightness(bottom, lower);
        colour(top, bottom, chroma);
    }
}

/// Cb and Cr of two rows, one pair for four pixels.
fn colour(top: &[u8], bottom: &[u8], to: &mut [u8]) {
    for ((a, b), out) in top
        .as_chunks::<8>()
        .0
        .iter()
        .zip(bottom.as_chunks::<8>().0)
        .zip(to.as_chunks_mut::<2>().0)
    {
        let sum = |i: usize| {
            i32::from(a[i]) + i32::from(a[i + 4]) + i32::from(b[i]) + i32::from(b[i + 4])
        };
        let (b, g, r) = (sum(0), sum(1), sum(2));
        // Four pixels are added up, so 1024 stands for one.
        out[0] = ((112 * b - 86 * g - 26 * r + (128 << 10) + 512) >> 10) as u8;
        out[1] = ((112 * r - 102 * g - 10 * b + (128 << 10) + 512) >> 10) as u8;
    }
}

fn brightness(from: &[u8], to: &mut [u8]) {
    for (p, y) in from.as_chunks::<4>().0.iter().zip(to) {
        let (b, g, r) = (u16::from(p[0]), u16::from(p[1]), u16::from(p[2]));
        *y = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colours_become_what_the_standard_says() {
        // Blue, green, red; then Y, Cb, Cr of BT.709 in the limited range.
        for (bgr, yuv) in [
            ([0, 0, 0], [16, 128, 128]),
            ([255, 255, 255], [235, 128, 128]),
            ([0, 0, 255], [63, 102, 240]),
            ([0, 255, 0], [173, 42, 26]),
            ([255, 0, 0], [32, 240, 118]),
        ] {
            let picture = [bgr[0], bgr[1], bgr[2], 9].repeat(4);
            let mut out = Vec::new();
            to_nv12(&picture, (2, 2), &mut out);
            assert_eq!(out.len(), 6);
            for (got, want) in out.iter().zip([yuv[0]; 4].iter().chain(&yuv[1..])) {
                assert!(got.abs_diff(*want) <= 1, "{bgr:?}: {out:?}, not {yuv:?}");
            }
        }
    }

    #[test]
    fn an_odd_edge_is_left_out_and_rows_stay_in_place() {
        // 5x3: white in the first row, black below, and the odd edges bright red.
        let (w, h) = (5, 3);
        let mut picture = vec![0u8; w * h * 4];
        for x in 0..w {
            picture[x * 4..x * 4 + 3].fill(255);
            picture[(2 * w + x) * 4 + 2] = 255;
        }
        for y in 0..h {
            picture[(y * w + 4) * 4..][..3].copy_from_slice(&[0, 0, 255]);
        }
        let mut out = Vec::new();
        to_nv12(&picture, (w, h), &mut out);
        assert_eq!(out[..8], [235, 235, 235, 235, 16, 16, 16, 16]);
        assert_eq!(out[8..], [128; 4]);
    }

    #[test]
    fn both_ways_of_computing_agree() {
        // Wider than whole steps of 16, rows with something after them, and an odd height.
        for (w, h) in [(16, 2), (34, 4), (71, 7), (1366, 6)] {
            let mut seed = 1u32;
            let picture: Vec<u8> = (0..w * h * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    // Often black or white: that is where sums could run over.
                    match seed >> 30 {
                        0 => 0,
                        1 => 255,
                        _ => (seed >> 20) as u8,
                    }
                })
                .collect();
            let mut fast = Vec::new();
            to_nv12(&picture, (w, h), &mut fast);
            let (even_w, even_h) = (w & !1, h & !1);
            let mut plain = vec![0; even_w * even_h * 3 / 2];
            convert(&picture, w, (even_w, even_h), &mut plain);
            assert_eq!(fast.len(), plain.len());
            for (i, (a, b)) in fast.iter().zip(&plain).enumerate() {
                assert!(a.abs_diff(*b) <= 1, "{w}x{h}, byte {i}: {a} and {b}");
            }
            // Brightness is computed the same way, not just nearly.
            assert_eq!(fast[..even_w * even_h], plain[..even_w * even_h]);
        }
    }
}
