//! NV12 → RGBA conversion (limited-range video levels).

/// Which YCbCr matrix a picture uses. Without colour metadata, HD content (720 lines and
/// up) is BT.709 and SD is BT.601, as players commonly assume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
}

impl Matrix {
    pub fn for_height(h: u32) -> Matrix {
        if h >= 720 { Matrix::Bt709 } else { Matrix::Bt601 }
    }
}

/// Converts an NV12 picture (`w × h`, both even) to opaque RGBA8 (which is also
/// premultiplied). Returns `None` if `nv12` is too short.
pub fn nv12_to_rgba(nv12: &[u8], w: u32, h: u32, m: Matrix) -> Option<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 || nv12.len() < w * h * 3 / 2 {
        return None;
    }
    // Fixed point (×2^14) coefficients for limited range: Y' 16–235, C 16–240.
    let (rv, gu, gv, bu) = match m {
        Matrix::Bt601 => (26149, 6419, 13320, 33050),
        Matrix::Bt709 => (29372, 3494, 8731, 34610),
    };
    const YS: i32 = 19077; // 255/219 × 2^14
    let (luma, chroma) = nv12.split_at(w * h);
    let mut out = vec![255u8; w * h * 4];
    for y in 0..h {
        let crow = &chroma[(y / 2) * w..(y / 2) * w + w];
        let lrow = &luma[y * w..y * w + w];
        let orow = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in (0..w).step_by(2) {
            let u = crow[x] as i32 - 128;
            let v = crow[x + 1] as i32 - 128;
            let r_off = rv * v;
            let g_off = -gu * u - gv * v;
            let b_off = bu * u;
            for dx in 0..2 {
                let yy = (lrow[x + dx] as i32 - 16) * YS;
                let px = &mut orow[(x + dx) * 4..(x + dx) * 4 + 3];
                px[0] = ((yy + r_off + 8192) >> 14).clamp(0, 255) as u8;
                px[1] = ((yy + g_off + 8192) >> 14).clamp(0, 255) as u8;
                px[2] = ((yy + b_off + 8192) >> 14).clamp(0, 255) as u8;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(y: u8, u: u8, v: u8) -> Vec<u8> {
        let mut p = vec![y; 4 * 2];
        p.extend([u, v, u, v]);
        p
    }

    #[test]
    fn converts_reference_colours() {
        let px = |p: &[u8], m| nv12_to_rgba(p, 4, 2, m).unwrap()[..4].to_vec();
        assert_eq!(px(&solid(16, 128, 128), Matrix::Bt601), vec![0, 0, 0, 255]);
        assert_eq!(px(&solid(235, 128, 128), Matrix::Bt601), vec![255, 255, 255, 255]);
        // BT.601 red: Y 81, Cb 90, Cr 240.
        let r = px(&solid(81, 90, 240), Matrix::Bt601);
        assert!(r[0] >= 250 && r[1] <= 5 && r[2] <= 5, "{r:?}");
        // BT.709 blue: Y 32, Cb 240, Cr 118.
        let b = px(&solid(32, 240, 118), Matrix::Bt709);
        assert!(b[2] >= 250 && b[0] <= 5 && b[1] <= 5, "{b:?}");
        assert!(nv12_to_rgba(&[0; 5], 4, 2, Matrix::Bt601).is_none());
        assert!(nv12_to_rgba(&[0; 12], 3, 2, Matrix::Bt601).is_none());
    }
}
