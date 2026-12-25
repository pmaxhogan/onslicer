//! Reading a binary STL export: validity, size and the `tri-set/1` fingerprint
//! that tells whether two exports are the same mesh.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HEADER: usize = 80;
const RECORD: usize = 50;

pub const FP_ALGO: &str = "tri-set/1";

/// What is known about an exported mesh, in the coordinates it came in.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Fingerprint {
    pub algo: String,
    /// Hash of the set of triangles: the same for any triangle order and any
    /// STL header.
    pub cad: String,
    pub tris: usize,
    pub volume: f64,
    pub area: f64,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
}

/// The first `len` hex digits of the SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8], len: usize) -> String {
    hex(&Sha256::digest(bytes), len)
}

fn hex(digest: &[u8], len: usize) -> String {
    let mut out: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    out.truncate(len);
    out
}

/// The text in the header, which names the Onshape release that wrote it.
pub fn stl_header(bytes: &[u8]) -> String {
    let end = bytes.len().min(HEADER);
    let text = String::from_utf8_lossy(&bytes[..end]);
    text.trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Fails unless `bytes` are a whole binary STL file with at least one triangle
/// and only finite coordinates.
pub fn fingerprint(bytes: &[u8]) -> Result<Fingerprint, String> {
    let count = bytes
        .get(HEADER..HEADER + 4)
        .map(|n| u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize)
        .ok_or("the export is not a binary STL file")?;
    let body = &bytes[HEADER + 4..];
    if body.len() != count * RECORD {
        return Err("the export is not a complete binary STL file".into());
    }
    if count == 0 {
        return Err("the export is empty".into());
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let (mut volume, mut area) = (0.0, 0.0);
    let mut triangles: Vec<[u8; 36]> = Vec::with_capacity(count);
    for record in body.as_chunks::<RECORD>().0 {
        let mut raw = [0u8; 36];
        raw.copy_from_slice(&record[12..48]);
        let mut v = [[0f32; 3]; 3];
        for (i, corner) in v.iter_mut().enumerate() {
            for (k, x) in corner.iter_mut().enumerate() {
                let o = 12 * i + 4 * k;
                *x = f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
                if !x.is_finite() {
                    return Err("the export has invalid coordinates".into());
                }
                min[k] = min[k].min(*x);
                max[k] = max[k].max(*x);
            }
        }
        let (a, b, c) = (
            v[0].map(f64::from),
            v[1].map(f64::from),
            v[2].map(f64::from),
        );
        let n = cross(sub(b, a), sub(c, a));
        area += dot(n, n).sqrt() / 2.0;
        volume += dot(a, cross(b, c)) / 6.0;
        triangles.push(rotated(raw));
    }
    triangles.sort_unstable();
    let mut hash = Sha256::new();
    for t in &triangles {
        hash.update(t);
    }
    Ok(Fingerprint {
        algo: FP_ALGO.into(),
        cad: hex(&hash.finalize(), 32),
        tris: count,
        volume,
        area,
        bbox_min: min,
        bbox_max: max,
    })
}

/// The triangle starting at its bytewise smallest corner, winding kept.
fn rotated(t: [u8; 36]) -> [u8; 36] {
    let mut best = t;
    let mut turned = t;
    for _ in 0..2 {
        turned.rotate_left(12);
        if turned[..12] < best[..12] {
            best = turned;
        }
    }
    best
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[cfg(test)]
pub mod tests {
    use super::*;

    type Triangle = [[f32; 3]; 3];

    pub fn stl(header: &str, triangles: &[Triangle]) -> Vec<u8> {
        let mut out = vec![0u8; HEADER];
        out[..header.len()].copy_from_slice(header.as_bytes());
        out.extend((triangles.len() as u32).to_le_bytes());
        for t in triangles {
            out.extend([0u8; 12]);
            for x in t.iter().flatten() {
                out.extend(x.to_le_bytes());
            }
            out.extend([0u8; 2]);
        }
        out
    }

    /// A right-angled tetrahedron with legs of `size`, facing outwards.
    pub fn tetra(size: f32) -> Vec<Triangle> {
        let (o, x, y, z) = (
            [0.0, 0.0, 0.0],
            [size, 0.0, 0.0],
            [0.0, size, 0.0],
            [0.0, 0.0, size],
        );
        vec![[o, y, x], [o, x, z], [o, z, y], [x, y, z]]
    }

    #[test]
    fn measures_a_solid() {
        let f = fingerprint(&stl("x", &tetra(6.0))).unwrap();
        assert_eq!(f.tris, 4);
        assert!((f.volume - 36.0).abs() < 1e-9);
        assert!((f.area - (54.0 + 6f64.powi(2) * 3f64.sqrt() / 2.0)).abs() < 1e-9);
        assert_eq!((f.bbox_min, f.bbox_max), ([0.0; 3], [6.0; 3]));
        assert_eq!(f.cad.len(), 32);
    }

    #[test]
    fn order_rotation_and_header_do_not_change_the_hash() {
        let a = tetra(6.0);
        let mut b = a.clone();
        b.reverse();
        b[1].rotate_left(1);
        let hash = |h, t: &[Triangle]| fingerprint(&stl(h, t)).unwrap().cad;
        assert_eq!(hash("one", &a), hash("another release", &b));
    }

    #[test]
    fn a_flipped_or_moved_triangle_changes_the_hash() {
        let a = tetra(6.0);
        let hash = |t: &[Triangle]| fingerprint(&stl("", t)).unwrap().cad;
        let mut flipped = a.clone();
        flipped[0].swap(1, 2);
        assert_ne!(hash(&a), hash(&flipped));
        let mut moved = a.clone();
        moved[3][0][0] = 6.000001;
        assert_ne!(hash(&a), hash(&moved));
        // The contract with the tool: the bytes count, not the value.
        let mut negative_zero = a.clone();
        negative_zero[0][0][0] = -0.0;
        assert_ne!(hash(&a), hash(&negative_zero));
    }

    /// The files and hashes of the project tool (tests/onslicer/project/tri_set
    /// in its repo), whose expected values come from a separate implementation.
    #[test]
    #[ignore = "needs ONSLICER_TRI_SET, the folder with the project tool's vectors"]
    fn agrees_with_the_project_tool() {
        let dir = std::path::PathBuf::from(std::env::var("ONSLICER_TRI_SET").unwrap());
        let expected = std::fs::read(dir.join("expected.json")).unwrap();
        let expected: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&expected).unwrap();
        assert!(!expected.is_empty());
        for (name, hashes) in expected {
            let mesh = fingerprint(&std::fs::read(dir.join(&name)).unwrap()).unwrap();
            assert_eq!(hashes["cad"], mesh.cad, "{name}");
        }
    }

    #[test]
    fn broken_files_are_refused() {
        let good = stl("", &tetra(1.0));
        assert!(fingerprint(&good[..good.len() - 1]).is_err());
        assert!(fingerprint(b"solid text").is_err());
        assert!(fingerprint(&stl("", &[])).unwrap_err().contains("empty"));
        let mut t = tetra(1.0);
        t[0][0][0] = f32::NAN;
        assert!(fingerprint(&stl("", &t)).unwrap_err().contains("invalid"));
    }

    #[test]
    fn the_header_is_readable_text() {
        assert_eq!(
            stl_header(&stl("STL by X, 1.2 ", &tetra(1.0))),
            "STL by X, 1.2"
        );
        assert_eq!(stl_header(b""), "");
    }

    #[test]
    fn hashes_are_cut_hex() {
        assert_eq!(sha256_hex(b"abc", 8), "ba7816bf");
    }
}
