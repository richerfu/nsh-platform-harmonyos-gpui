//! Polygon clipping geometry: resolving CSS `polygon()` vertices,
//! convexity detection, exact `NonZero`/`EvenOdd` point containment, and
//! horizontal-slab decomposition into disjoint convex pieces for polygons
//! that are concave or self-intersecting (for example, a five-point star
//! with an `evenodd` center hole).
//!
//! Kept free of GPUI/OHOS types so host unit tests exercise it directly.

use nsh_core::{Point, Points, Size, canvas::FillRule, geometry::Percentage};

/// A 2D point in logical coordinates.
pub(crate) type Pt = (f32, f32);

/// Resolves `ClipPath::Polygon` points against a box of `size`.
#[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
pub(crate) fn resolve_polygon(
    points: &[(Point<Percentage>, Point<Points>)],
    size: Size<Points>,
) -> Vec<Pt> {
    points
        .iter()
        .map(|(pct, off)| {
            (
                pct.x.0 * size.width.0 + off.x.0,
                pct.y.0 * size.height.0 + off.y.0,
            )
        })
        .collect()
}

/// Returns true iff `poly` is a simple (non-self-intersecting) convex
/// polygon with non-zero area.
///
/// Checking consistent cross-product signs alone is not sufficient: a
/// regular five-point star turns in the same direction at every vertex yet
/// winds twice around its center (`|sum_turns| == 4π`). Requiring the sum
/// of signed exterior turning angles to equal `±2π` rejects stars and
/// multi-winding polygons.
pub(crate) fn is_convex(poly: &[Pt]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    // Filter out consecutive duplicate vertices.
    let mut pts: Vec<Pt> = Vec::with_capacity(poly.len());
    for &p in poly {
        if pts
            .last()
            .is_none_or(|&(lx, ly)| (p.0 - lx).hypot(p.1 - ly) > 1e-4)
        {
            pts.push(p);
        }
    }
    while pts.len() > 1
        && (pts[0].0 - pts[pts.len() - 1].0).hypot(pts[0].1 - pts[pts.len() - 1].1) <= 1e-4
    {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return false;
    }

    let mut sign = 0i8;
    let mut turn_sum = 0.0f64;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let c = pts[(i + 2) % n];
        let u = (f64::from(b.0 - a.0), f64::from(b.1 - a.1));
        let v = (f64::from(c.0 - b.0), f64::from(c.1 - b.1));
        let cross = u.0 * v.1 - u.1 * v.0;
        let dot = u.0 * v.0 + u.1 * v.1;
        if cross.abs() > 1e-6 {
            let s = if cross > 0.0 { 1 } else { -1 };
            if sign == 0 {
                sign = s;
            } else if sign != s {
                return false;
            }
        } else if dot < 0.0 {
            // 180-degree reversal along an edge is non-simple.
            return false;
        }
        turn_sum += cross.atan2(dot);
    }
    sign != 0 && (turn_sum.abs() - std::f64::consts::TAU).abs() < 1e-2
}

/// Exact point-in-polygon test honoring `FillRule::NonZero` and
/// `FillRule::EvenOdd`.
pub(crate) fn point_in_polygon(poly: &[Pt], rule: FillRule, p: Pt) -> bool {
    let Some(&mut_last) = poly.last() else {
        return false;
    };
    let mut a = mut_last;
    let (mut crossings, mut winding) = (0u32, 0i32);
    for &b in poly {
        if (a.1 <= p.1) != (b.1 <= p.1) {
            let t = (p.1 - a.1) / (b.1 - a.1);
            if p.0 < a.0 + (b.0 - a.0) * t {
                crossings += 1;
                winding += if b.1 > a.1 { 1 } else { -1 };
            }
        }
        a = b;
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => crossings % 2 == 1,
    }
}

/// Returns true iff every vertex of `inner` lies inside (or on the boundary
/// of) the convex polygon `outer`.
#[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
pub(crate) fn convex_contains_all(outer: &[Pt], inner: &[Pt]) -> bool {
    if outer.len() < 3 || inner.is_empty() {
        return false;
    }
    let area2 = signed_area2(outer);
    if area2.abs() <= 1e-6 {
        return false;
    }
    let sign = area2.signum();
    let n = outer.len();
    inner.iter().all(|&p| {
        (0..n).all(|i| {
            let a = outer[i];
            let b = outer[(i + 1) % n];
            let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
            cross * sign >= -1e-4
        })
    })
}

fn signed_area2(poly: &[Pt]) -> f32 {
    let n = poly.len();
    let mut sum = 0.0f32;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        sum += a.0 * b.1 - b.0 * a.1;
    }
    sum
}

/// Decomposes any polygon (convex, concave, or self-intersecting) into a
/// set of disjoint convex polygons (triangles and trapezoids) covering the
/// exact region defined by `rule`.
///
/// Horizontal slabs are split at every vertex Y and every pairwise edge
/// intersection Y so self-crossings (such as a star's inner pentagon under
/// `FillRule::EvenOdd`) are separated cleanly.
pub(crate) fn decompose_to_convex(poly: &[Pt], rule: FillRule) -> Vec<Vec<Pt>> {
    if poly.len() < 3 {
        return Vec::new();
    }
    if is_convex(poly) {
        return vec![poly.to_vec()];
    }

    let n = poly.len();
    let mut edges: Vec<(Pt, Pt)> = Vec::with_capacity(n);
    let mut ys: Vec<f32> = Vec::with_capacity(n * 2);
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        ys.push(a.1);
        if (b.1 - a.1).abs() > 1e-5 {
            edges.push((a, b));
        }
    }
    if edges.len() < 2 {
        return Vec::new();
    }

    // Add Y coordinates of all proper edge-edge intersections.
    for i in 0..edges.len() {
        let (a, b) = edges[i];
        for &(c, d) in &edges[i + 1..] {
            if let Some(y) = segment_intersection_y(a, b, c, d) {
                ys.push(y);
            }
        }
    }
    ys.sort_by(f32::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

    let mut pieces = Vec::new();
    let mut crossings: Vec<(f32, f32, f32, i32)> = Vec::new();
    for pair in ys.windows(2) {
        let (y0, y1) = (pair[0], pair[1]);
        if y1 - y0 <= 1e-4 {
            continue;
        }
        let ym = 0.5 * (y0 + y1);
        crossings.clear();
        for &(a, b) in &edges {
            let (lo, hi) = if a.1 < b.1 { (a.1, b.1) } else { (b.1, a.1) };
            if lo < ym && ym < hi {
                let inv = 1.0 / (b.1 - a.1);
                let x0 = a.0 + (b.0 - a.0) * ((y0 - a.1) * inv);
                let x1 = a.0 + (b.0 - a.0) * ((y1 - a.1) * inv);
                let xm = a.0 + (b.0 - a.0) * ((ym - a.1) * inv);
                let dir = if b.1 > a.1 { 1 } else { -1 };
                crossings.push((xm, x0, x1, dir));
            }
        }
        if crossings.len() < 2 {
            continue;
        }
        crossings.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| (a.1 + a.2).total_cmp(&(b.1 + b.2)))
        });

        let mut parity = 0u32;
        let mut winding = 0i32;
        for i in 0..crossings.len() - 1 {
            parity += 1;
            winding += crossings[i].3;
            let inside = match rule {
                FillRule::EvenOdd => parity % 2 == 1,
                FillRule::NonZero => winding != 0,
            };
            if !inside {
                continue;
            }
            let (_, lx0, lx1, _) = crossings[i];
            let (_, rx0, rx1, _) = crossings[i + 1];
            let raw = [(lx0, y0), (rx0, y0), (rx1, y1), (lx1, y1)];
            let mut quad: Vec<Pt> = Vec::with_capacity(4);
            for p in raw {
                if quad
                    .last()
                    .is_none_or(|&(qx, qy)| (p.0 - qx).hypot(p.1 - qy) > 1e-4)
                {
                    quad.push(p);
                }
            }
            if quad.len() > 1
                && (quad[0].0 - quad[quad.len() - 1].0).hypot(quad[0].1 - quad[quad.len() - 1].1)
                    <= 1e-4
            {
                quad.pop();
            }
            if quad.len() >= 3 && signed_area2(&quad).abs() > 1e-4 {
                pieces.push(quad);
            }
        }
    }
    pieces
}

fn segment_intersection_y(a: Pt, b: Pt, c: Pt, d: Pt) -> Option<f32> {
    let (r_x, r_y) = (f64::from(b.0 - a.0), f64::from(b.1 - a.1));
    let (s_x, s_y) = (f64::from(d.0 - c.0), f64::from(d.1 - c.1));
    let denom = r_x * s_y - r_y * s_x;
    if denom.abs() <= 1e-9 {
        return None;
    }
    let (q_x, q_y) = (f64::from(c.0 - a.0), f64::from(c.1 - a.1));
    let t = (q_x * s_y - q_y * s_x) / denom;
    let u = (q_x * r_y - q_y * r_x) / denom;
    const EPS: f64 = 1e-5;
    if t > EPS && t < 1.0 - EPS && u > EPS && u < 1.0 - EPS {
        Some((f64::from(a.1) + t * r_y) as f32)
    } else {
        None
    }
}

/// Intersects two single-channel anti-aliased clip masks in place
/// (`dst[i] = round(dst[i] * src[i] / 255)`).
pub(crate) fn intersect_mask_bytes(dst: &mut [u8], src: &[u8]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = ((u16::from(*d) * u16::from(s) + 127) / 255) as u8;
    }
}
