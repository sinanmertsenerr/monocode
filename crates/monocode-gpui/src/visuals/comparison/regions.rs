//! Work with the two decoded preview buffers, never paths or original files.
#[derive(Clone, Debug, Default)]
pub(crate) struct Changes {
    pub changed: usize,
    pub rects: Vec<[usize; 4]>,
}

fn union([l, t, r, b]: [usize; 4], [x, y, u, v]: [usize; 4]) -> [usize; 4] {
    [l.min(x), t.min(y), r.max(u), b.max(v)]
}

/// Pixel-exact count, approximate grouping. Keep one tight box per connected
/// group of nearby tiles. Limit work and intermediate storage even on noise.
pub(crate) fn analyze([a, b]: [&[u8]; 2], w: usize, h: usize) -> Option<Changes> {
    let pixels = w.checked_mul(h)?;
    if !(1..=4_194_304).contains(&pixels) || a.len() != pixels * 4 || a.len() != b.len() {
        return None;
    }
    let tile = w.max(h).div_ceil(64);
    let cols = w.div_ceil(tile);
    let rows = h.div_ceil(tile);
    let mut grid = vec![None; cols * rows];
    let mut output = Changes::default();
    for (i, (p, q)) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .enumerate()
    {
        if p == q || (p[3] == 0 && q[3] == 0) {
            continue;
        }
        let x = i % w;
        let y = i / w;
        output.changed += 1;
        let cell = &mut grid[(y / tile) * cols + x / tile];
        let dot = [x, y, x + 1, y + 1];
        *cell = Some(cell.map_or(dot, |r| union(r, dot)));
    }
    let mut todo = Vec::new();
    for i in 0..grid.len() {
        let Some(mut rect) = grid[i].take() else {
            continue;
        };
        todo.push(i);
        while let Some(k) = todo.pop() {
            let x = k % cols;
            let y = k / cols;
            for v in y.saturating_sub(1)..=(y + 1).min(rows - 1) {
                for u in x.saturating_sub(1)..=(x + 1).min(cols - 1) {
                    let at = v * cols + u;
                    if let Some(other) = grid[at].take() {
                        rect = union(rect, other);
                        todo.push(at);
                    }
                }
            }
        }
        output.rects.push(rect);
    }
    // Dense speckles (e.g. compression) should not drown the result in borders.
    if output.rects.len() > 12 {
        let all = output.rects.iter().copied().reduce(union)?;
        output.rects = vec![all];
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_changed_bounds_preserve_one_pixel_and_disconnected_islands() {
        let mut a = vec![255; 96 * 64 * 4];
        let b = a.clone();
        a[4 * (96 * 2 + 3)] = 0;
        for i in 0..14 {
            a[4 * (96 * 61 + 76 + i) + 1] = 0;
        }
        let d = analyze([&a, &b], 96, 64).unwrap();
        assert_eq!(d.changed, 15);
        assert_eq!(d.rects.len(), 2);
        assert!(d.rects.contains(&[3, 2, 4, 3]));
        assert!(d.rects.contains(&[76, 61, 90, 62]));
    }
    #[test]
    fn invisible_rgb_never_registers_as_a_visible_change() {
        let a = [0, 200, 56, 0];
        let mut b = [0, 0, 0, 0];
        assert_eq!(analyze([&a, &b], 1, 1).unwrap().changed, 0);
        b[3] = 1;
        assert_eq!(analyze([&a, &b], 1, 1).unwrap().changed, 1);
    }
    #[test]
    fn malformed_inputs_and_extreme_dimensions_do_not_allocate() {
        assert!(analyze([&[1], &[]], 1, 1).is_none());
        assert!(analyze([&[], &[]], 0, 0).is_none());
        assert!(analyze([&[], &[]], usize::MAX, usize::MAX).is_none());
    }
}
