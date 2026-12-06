//! Door swings read from the drawing's own line work, for `detect`.
//!
//! A swing is a quarter-circle arc (a Bézier, or a run of short chords as
//! most CAD exports write it) centred on the hinge, plus a straight leaf from
//! the hinge to one end of the arc, as long as the radius. Wall corners, stair
//! nosings, tags and light fixtures have no such arc + leaf, so they never
//! match; and the box is the swing's own extent, not a model's guess.
//!
//! Everything here is in paper points (y down), so circles stay circles.

pub type Pt = (f64, f64);
pub type Seg = (Pt, Pt);

/// One door leaf's swing.
#[derive(Debug, Clone, PartialEq)]
pub struct Swing {
	pub hinge: Pt,
	pub radius: f64,
	/// Arc end where the open leaf is drawn.
	pub leaf_end: Pt,
	/// Arc end where the leaf closes (on the opening).
	pub free_end: Pt,
	pub sweep_deg: f64,
	/// x0, y0, x1, y1 around hinge, arc and leaf.
	pub bbox: (f64, f64, f64, f64),
}

/// A door: one swing, or a pair meeting in the middle of one opening.
#[derive(Debug, Clone, PartialEq)]
pub struct Door {
	pub bbox: (f64, f64, f64, f64),
	pub leaves: usize,
	pub radius: f64,
}

fn dist(a: Pt, b: Pt) -> f64 {
	(a.0 - b.0).hypot(a.1 - b.1)
}

fn len(s: &Seg) -> f64 {
	dist(s.0, s.1)
}

type Grid = std::collections::HashMap<(i64, i64), Vec<(usize, bool)>>;
/// x0, y0, x1, y1.
type Rect = (f64, f64, f64, f64);
const EVERYWHERE: Rect = (f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY);

/// Endpoints bucketed on grids so the segment ends near a point are found
/// quickly whatever the reach: grid `j` has cells of 2^j pt and is made when
/// a search first needs it, so every search reads only a few cells.
struct Ends<'a> {
	keep: &'a [usize],
	grids: Vec<std::cell::OnceCell<Grid>>,
}

impl<'a> Ends<'a> {
	fn new(keep: &'a [usize]) -> Self {
		Self { keep, grids: (0..40).map(|_| std::cell::OnceCell::new()).collect() }
	}

	/// Segment ends within `tol` of `p` and inside `within` (segment index,
	/// true = its `.1` end), put in `out`. Returns how many ends it looked at.
	fn near(&self, segs: &[Seg], p: Pt, tol: f64, within: Rect, out: &mut Vec<(usize, bool)>) -> usize {
		out.clear();
		// No sheet is this big (and there would be no end of cells to read).
		if tol.is_nan() || tol >= 1e11 {
			return 0;
		}
		// Cells about the size of the search, so it reads at most six each way.
		let mut j = 0;
		while j + 1 < self.grids.len() && ((1u64 << j) as f64) * 2.0 < tol {
			j += 1;
		}
		let cell = (1u64 << j) as f64;
		let grid = self.grids[j].get_or_init(|| {
			let mut grid = Grid::new();
			for &i in self.keep {
				for (end, q) in [(false, segs[i].0), (true, segs[i].1)] {
					grid.entry(((q.0 / cell).floor() as i64, (q.1 / cell).floor() as i64)).or_default().push((i, end));
				}
			}
			grid
		});
		// A hair wider than `tol`, so rounding never drops an end on the rim.
		let reach = tol * (1.0 + 1e-12) + 1e-9;
		let at = |v: f64| (v / cell).floor() as i64;
		let (x0, y0, x1, y1) = (at(within.0.max(p.0 - reach)), at(within.1.max(p.1 - reach)), at(within.2.min(p.0 + reach)), at(within.3.min(p.1 + reach)));
		let mut looked = 0;
		for cx in x0..=x1 {
			for cy in y0..=y1 {
				for &(i, end) in grid.get(&(cx, cy)).map(Vec::as_slice).unwrap_or(&[]) {
					looked += 1;
					let q = if end { segs[i].1 } else { segs[i].0 };
					if dist(p, q) <= tol {
						out.push((i, end));
					}
				}
			}
		}
		looked
	}
}

/// Signed turn (radians) from direction a→b to direction b→c.
fn turn(a: Pt, b: Pt, c: Pt) -> f64 {
	let (u, v) = ((b.0 - a.0, b.1 - a.1), (c.0 - b.0, c.1 - b.1));
	(u.0 * v.1 - u.1 * v.0).atan2(u.0 * v.0 + u.1 * v.1)
}

/// Box around the part of the disc of radius `r` at `b` that lies at turns
/// `turns.0..=turns.1` (radians) from the heading `dir`: where a chord that
/// carries a run on from `b` can start.
fn sector_box(b: Pt, dir: f64, turns: (f64, f64), r: f64) -> Rect {
	let (a0, a1) = (dir + turns.0 - 1e-6, dir + turns.1 + 1e-6);
	let mut edge = vec![a0, a1];
	// The disc's own left, right, top and bottom, where the sector spans them.
	edge.extend((0..4).map(|k| k as f64 * std::f64::consts::FRAC_PI_2).filter(|ax| (ax - a0).rem_euclid(std::f64::consts::TAU) <= a1 - a0));
	let pad = r * 1e-6 + 1e-6;
	let (mut x0, mut y0, mut x1, mut y1) = (b.0 - pad, b.1 - pad, b.0 + pad, b.1 + pad);
	for a in edge {
		let (x, y) = (b.0 + r * a.cos(), b.1 + r * a.sin());
		(x0, y0, x1, y1) = (x0.min(x - pad), y0.min(y - pad), x1.max(x + pad), y1.max(y + pad));
	}
	(x0, y0, x1, y1)
}

/// Ends a search when it is asked to (the estimator's Stop), or by itself once
/// it has done far more work than a drawing needs (line work so dense that
/// reading it would take minutes).
struct Limit<'a> {
	stop: &'a dyn Fn() -> bool,
	/// Segment ends and lines looked at so far.
	work: u64,
	hit: bool,
}

impl Limit<'_> {
	fn over(&mut self) -> bool {
		self.hit = self.hit || self.work > WORK_BUDGET || (self.stop)();
		self.hit
	}
}

const JOIN_TOL: f64 = 0.35;
const MAX_TURN: f64 = 0.7; // ~40° per chord: a quarter arc in 3+ chords
const MIN_TURN: f64 = 0.004;
/// Work a search may do before it gives up (see `Limit`).
const WORK_BUDGET: u64 = 250_000_000;

/// Grows a smoothly, consistently turning run of chords from `seed`. Hops a
/// short gap too: CAD often trims a swing where it passes behind a wall.
fn grow(segs: &[Seg], ends: &Ends, seed: usize, mark: &mut [usize], limit: &mut Limit) -> (Vec<Pt>, Vec<usize>) {
	let mut pts = vec![segs[seed].0, segs[seed].1];
	let mut taken = vec![seed];
	// `mark[i] == stamp`: chord `i` is in this run.
	let stamp = seed + 1;
	mark[seed] = stamp;
	let mut sign = 0.0;
	// Typical chord length so far (trimmed chords can be much shorter).
	let mut chord = len(&segs[seed]);
	let mut found = Vec::new();
	for forward in [true, false] {
		if !forward {
			pts.reverse();
		}
		loop {
			if limit.over() {
				break;
			}
			let n = pts.len();
			let (a, b) = (pts[n - 2], pts[n - 1]);
			// Once the run has a shape, it stays on its circle.
			let circle = if n >= 4 { fit_circle(&pts) } else { None };
			let on_circle = |q: &[Pt]| circle.is_none_or(|(c, r, _)| q.iter().all(|p| (dist(*p, c) - r).abs() <= (0.05 * r).max(0.5)));
			// Walking backwards the turns flip sign.
			let bends = |t: f64| {
				let s = if forward { t } else { -t };
				(MIN_TURN..=MAX_TURN).contains(&t.abs()) && (sign == 0.0 || s.signum() == sign)
			};
			let mut best: Option<(f64, usize, Vec<Pt>)> = None;
			limit.work += (n + ends.near(segs, b, JOIN_TOL, EVERYWHERE, &mut found) + 4 * found.len()) as u64;
			for &(i, end) in &found {
				if mark[i] == stamp {
					continue;
				}
				let c = if end { segs[i].0 } else { segs[i].1 };
				let (l, t) = (dist(b, c), turn(a, b, c));
				if l < chord / 20.0 || l > chord * 4.0 || !bends(t) || !on_circle(&[c]) {
					continue;
				}
				if best.as_ref().is_none_or(|bb| t.abs() < bb.0) {
					best = Some((t.abs(), i, vec![c]));
				}
			}
			if best.is_none() && n >= 3 {
				// A gap of up to two chords, continuing the same curve: only
				// ends ahead of `b`, within the turn a chord may make, can.
				let turns = match (sign == 0.0, forward == (sign > 0.0)) {
					(true, _) => (-MAX_TURN, MAX_TURN),
					(_, true) => (0.0, MAX_TURN),
					_ => (-MAX_TURN, 0.0),
				};
				let ahead = sector_box(b, (b.1 - a.1).atan2(b.0 - a.0), turns, chord * 2.0);
				limit.work += (ends.near(segs, b, chord * 2.0, ahead, &mut found) + 4 * found.len()) as u64;
				// Of equal candidates, the first in reading order (by 1 pt
				// cell, then segment), whichever grid listed them.
				let mut first = (0, 0, 0, false);
				for &(i, end) in &found {
					if mark[i] == stamp {
						continue;
					}
					let (q, c) = if end { (segs[i].1, segs[i].0) } else { (segs[i].0, segs[i].1) };
					if dist(b, q) <= JOIN_TOL {
						continue;
					}
					let l = dist(q, c);
					if l < chord / 20.0 || l > chord * 4.0 {
						continue;
					}
					let t1 = turn(a, b, q);
					if !bends(t1) {
						continue;
					}
					let t2 = turn(b, q, c);
					if !bends(t2) || !on_circle(&[q, c]) {
						continue;
					}
					let (score, order) = (t1.abs() + t2.abs(), (q.0.floor() as i64, q.1.floor() as i64, i, end));
					if best.as_ref().is_none_or(|bb| score < bb.0 || (score == bb.0 && order < first)) {
						best = Some((score, i, vec![q, c]));
						first = order;
					}
				}
			}
			let Some((_, i, next)) = best else { break };
			if sign == 0.0 {
				let t = turn(a, b, next[0]);
				sign = if forward { t.signum() } else { -t.signum() };
			}
			chord = chord.max(len(&segs[i]));
			taken.push(i);
			mark[i] = stamp;
			pts.extend(next);
			if taken.len() > 400 {
				break;
			}
		}
	}
	(pts, taken)
}

/// Least-squares circle through points: (centre, radius, worst miss).
pub fn fit_circle(pts: &[Pt]) -> Option<(Pt, f64, f64)> {
	if pts.len() < 3 {
		return None;
	}
	let n = pts.len() as f64;
	let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
	// Kåsa fit on centred coordinates: x² + y² + D x + E y + F = 0.
	let (mut sxx, mut sxy, mut syy, mut sx, mut sy) = (0.0, 0.0, 0.0, 0.0, 0.0);
	let (mut sxz, mut syz, mut sz) = (0.0, 0.0, 0.0);
	for p in pts {
		let (x, y) = (p.0 - mx, p.1 - my);
		let z = x * x + y * y;
		sxx += x * x;
		sxy += x * y;
		syy += y * y;
		sx += x;
		sy += y;
		sxz += x * z;
		syz += y * z;
		sz += z;
	}
	let m = [[sxx, sxy, sx], [sxy, syy, sy], [sx, sy, n]];
	let rhs = [-sxz, -syz, -sz];
	let det = |m: &[[f64; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
	let d0 = det(&m);
	if d0.abs() < 1e-12 {
		return None;
	}
	let solve = |k: usize| {
		let mut mm = m;
		for r in 0..3 {
			mm[r][k] = rhs[r];
		}
		det(&mm) / d0
	};
	let (d, e, f) = (solve(0), solve(1), solve(2));
	let (cx, cy) = (-d / 2.0, -e / 2.0);
	let r2 = cx * cx + cy * cy - f;
	if r2.is_nan() || r2 <= 0.0 {
		return None;
	}
	let r = r2.sqrt();
	let c = (cx + mx, cy + my);
	let miss = pts.iter().map(|p| (dist(*p, c) - r).abs()).fold(0.0, f64::max);
	Some((c, r, miss))
}

/// Total signed angle swept by `pts` around `c` (radians), None if it doubles back.
fn sweep(pts: &[Pt], c: Pt) -> Option<f64> {
	let mut total = 0.0;
	let mut sign = 0.0;
	for w in pts.windows(2) {
		let (a0, a1) = ((w[0].1 - c.1).atan2(w[0].0 - c.0), (w[1].1 - c.1).atan2(w[1].0 - c.0));
		let mut d = a1 - a0;
		while d > std::f64::consts::PI {
			d -= std::f64::consts::TAU;
		}
		while d < -std::f64::consts::PI {
			d += std::f64::consts::TAU;
		}
		if sign != 0.0 && d.signum() != sign {
			return None;
		}
		sign = d.signum();
		total += d;
	}
	Some(total.abs())
}

/// How much of the ray hinge→`end` (length `r`) is drawn by straight lines.
fn ray_cover(segs: &[Seg], near: &[usize], hinge: Pt, end: Pt, r: f64) -> f64 {
	let u = ((end.0 - hinge.0) / r, (end.1 - hinge.1) / r);
	let perp_tol = (0.06 * r).max(1.2);
	let mut spans: Vec<(f64, f64)> = Vec::new();
	for &i in near {
		let s = &segs[i];
		let proj = |p: Pt| {
			let (dx, dy) = (p.0 - hinge.0, p.1 - hinge.1);
			(dx * u.0 + dy * u.1, (dx * u.1 - dy * u.0).abs())
		};
		let ((t0, d0), (t1, d1)) = (proj(s.0), proj(s.1));
		if d0 > perp_tol || d1 > perp_tol {
			continue;
		}
		let (lo, hi) = (t0.min(t1), t0.max(t1));
		// A leaf starts at the hinge; a line running on through it (a
		// fixture's cross, a diameter) is not one.
		if lo < -0.15 * r || lo > 1.1 * r || hi - lo < 0.05 * r {
			continue;
		}
		spans.push((lo.max(0.0), hi.min(r)));
	}
	spans.sort_by(|a, b| a.0.total_cmp(&b.0));
	let (mut covered, mut reach) = (0.0, f64::NEG_INFINITY);
	for (lo, hi) in spans {
		if hi <= reach {
			continue;
		}
		covered += hi - lo.max(reach);
		reach = hi;
	}
	covered
}

/// Whether more of the same circle is drawn beyond the arc (a full or dashed
/// circle, a fixture), which a door swing never has.
fn circle_continues(segs: &[Seg], near: &[usize], c: Pt, r: f64, pts: &[Pt]) -> bool {
	let (pi, tau) = (std::f64::consts::PI, std::f64::consts::TAU);
	let ang = |p: Pt| (p.1 - c.1).atan2(p.0 - c.0);
	let mut signed = 0.0;
	for w in pts.windows(2) {
		signed += (ang(w[1]) - ang(w[0]) + 3.0 * pi).rem_euclid(tau) - pi;
	}
	let start = ang(pts[0]);
	// Angle from the arc's start, the way it sweeps.
	let along = |p: Pt| if signed >= 0.0 { (ang(p) - start).rem_euclid(tau) } else { (start - ang(p)).rem_euclid(tau) };
	let (lo, hi) = (signed.abs() + 10f64.to_radians(), tau - 10f64.to_radians());
	let tol = (0.015 * r).max(0.3);
	let mut spans: Vec<(f64, f64)> = Vec::new();
	for &i in near {
		let s = &segs[i];
		let l = len(s);
		if l < (0.03 * r).max(0.5) || (dist(s.0, c) - r).abs() > tol || (dist(s.1, c) - r).abs() > tol {
			continue;
		}
		// A chord of the circle runs square to the radius at its middle.
		let m = ((s.0 .0 + s.1 .0) / 2.0, (s.0 .1 + s.1 .1) / 2.0);
		let (dx, dy) = ((s.1 .0 - s.0 .0) / l, (s.1 .1 - s.0 .1) / l);
		let (rx, ry) = ((m.0 - c.0) / dist(m, c).max(1e-9), (m.1 - c.1) / dist(m, c).max(1e-9));
		if (dx * rx + dy * ry).abs() > 0.2 {
			continue;
		}
		let (a, b) = (along(s.0), along(s.1));
		let (a, b) = (a.min(b), a.max(b));
		if b - a > pi {
			continue;
		}
		let (a, b) = (a.max(lo), b.min(hi));
		if b > a {
			spans.push((a, b));
		}
	}
	spans.sort_by(|a, b| a.0.total_cmp(&b.0));
	let (mut covered, mut reach) = (0.0, f64::NEG_INFINITY);
	for (a, b) in spans {
		if b <= reach {
			continue;
		}
		covered += b - a.max(reach);
		reach = b;
	}
	covered > 30f64.to_radians()
}

/// Drops stray points off the ends of a run (a wall stub it ran into) that
/// are off the circle through the rest.
fn trim_to_circle(mut pts: Vec<Pt>) -> Vec<Pt> {
	while pts.len() >= 6 {
		let Some((c, r, _)) = fit_circle(&pts[1..pts.len() - 1]) else { break };
		let tol = (0.012 * r).max(0.25);
		let off = |p: Pt| (dist(p, c) - r).abs();
		let (a, b) = (off(pts[0]), off(pts[pts.len() - 1]));
		if a <= tol && b <= tol {
			break;
		}
		if a >= b {
			pts.remove(0);
		} else {
			pts.pop();
		}
	}
	pts
}

/// The open leaf: a straight line from the hinge out to one end of the arc,
/// about as long as the radius (it may be split where a wall crosses it).
/// Returns whether it is at `ends[1]`, and its tip.
fn leaf(segs: &[Seg], near: &[usize], c: Pt, r: f64, ends: [Pt; 2]) -> Option<(bool, Pt)> {
	let tol = (0.1 * r).max(1.5);
	let dirs: Vec<(f64, f64)> = ends.iter().map(|e| ((e.0 - c.0) / dist(*e, c), (e.1 - c.1) / dist(*e, c))).collect();
	let mut best: Option<(f64, bool, Pt)> = None;
	for &i in near {
		let s = &segs[i];
		for (a, b) in [(s.0, s.1), (s.1, s.0)] {
			let l = dist(c, b);
			if dist(a, c) > tol || !(0.3 * r..=1.2 * r).contains(&l) {
				continue;
			}
			let u = ((b.0 - c.0) / l, (b.1 - c.1) / l);
			for (k, v) in dirs.iter().enumerate() {
				// Pointing at that arc end (within 15°), and the arc comes
				// right up to the leaf's tip.
				let tip = (c.0 + u.0 * r, c.1 + u.1 * r);
				if u.0 * v.0 + u.1 * v.1 < 0.966 || dist(tip, ends[k]) > (0.25 * r).max(1.0) {
					continue;
				}
				let cover = ray_cover(segs, near, c, tip, r);
				if cover >= 0.7 * r && best.as_ref().is_none_or(|bb| cover > bb.0) {
					best = Some((cover, k == 1, tip));
				}
			}
		}
	}
	best.map(|b| (b.1, b.2))
}

/// Door swings among `segs` (points), radius within `r_range` (points).
pub fn find_swings(segs: &[Seg], r_range: (f64, f64)) -> Vec<Swing> {
	find_swings_until(segs, r_range, &|| false).0
}

/// [`find_swings`] that can be stopped: `stop` is asked all through the
/// search, which also ends by itself on line work too dense to read (see
/// `Limit`). Returns the swings found and whether all the line work was read.
pub fn find_swings_until(segs: &[Seg], r_range: (f64, f64), stop: &dyn Fn() -> bool) -> (Vec<Swing>, bool) {
	let (rmin, rmax) = r_range;
	// A line drawn again on top of itself (overlaid xrefs, a block inserted
	// twice) adds nothing, and a thousand copies would be read a thousand times.
	let mut drawn = std::collections::HashSet::new();
	let segs: Vec<Seg> = segs
		.iter()
		.filter(|s| {
			let bits = |p: Pt| ((p.0 + 0.0).to_bits(), (p.1 + 0.0).to_bits());
			let (a, b) = (bits(s.0), bits(s.1));
			drawn.insert(if a <= b { (a, b) } else { (b, a) })
		})
		.copied()
		.collect();
	let segs = segs.as_slice();
	// Arc chords: short pieces (a quarter arc is drawn in 3+ of them).
	let max_chord = rmax * 0.8;
	let chords: Vec<usize> = (0..segs.len()).filter(|&i| (0.2..=max_chord).contains(&len(&segs[i]))).collect();
	let ends = Ends::new(&chords);
	// All line work, found by its ends: leaf lines, the rest of a circle.
	let lines: Vec<usize> = (0..segs.len()).filter(|&i| len(&segs[i]) >= 0.2).collect();
	let line_ends = Ends::new(&lines);
	// Lines count for a swing when their middle is within two cells of its hinge.
	let cell = rmax.max(1.0);
	let cell_of = |p: Pt| ((p.0 / cell).floor() as i64, (p.1 / cell).floor() as i64);
	let mut found = Vec::new();
	let mut out: Vec<Swing> = Vec::new();
	// Chords already in a grown run: seeding from them again finds the same run.
	let mut seen = vec![false; segs.len()];
	let mut mark = vec![0; segs.len()];
	let mut limit = Limit { stop, work: 0, hit: false };
	for &seed in &chords {
		if seen[seed] {
			continue;
		}
		let (pts, taken) = grow(segs, &ends, seed, &mut mark, &mut limit);
		// A run that was cut short is not judged.
		if limit.over() {
			break;
		}
		if pts.len() >= 5 {
			for i in taken {
				seen[i] = true;
			}
		}
		let pts = trim_to_circle(pts);
		if pts.len() < 4 {
			continue;
		}
		let Some((c, r, miss)) = fit_circle(&pts) else { continue };
		if r < rmin || r > rmax || miss > (0.04 * r).max(0.4) {
			continue;
		}
		let Some(sw) = sweep(&pts, c) else { continue };
		let deg = sw.to_degrees();
		if !(75.0..=115.0).contains(&deg) {
			continue;
		}
		let (e0, e1) = (pts[0], pts[pts.len() - 1]);
		// Lines around the hinge. A leaf line, a piece of the leaf's ray or
		// of the circle has an end within about 1.2 r of it, so only those
		// are fetched (however wide `r_range` is), in reading order: by the
		// cell of their middle, then as drawn.
		let (cx, cy) = cell_of(c);
		limit.work += line_ends.near(segs, c, 1.3 * r + 2.0, EVERYWHERE, &mut found) as u64;
		let mut near: Vec<(i64, i64, usize)> = found
			.iter()
			.map(|&(i, _)| {
				let (mx, my) = cell_of(((segs[i].0 .0 + segs[i].1 .0) / 2.0, (segs[i].0 .1 + segs[i].1 .1) / 2.0));
				(mx, my, i)
			})
			.filter(|m| m.0.abs_diff(cx) <= 2 && m.1.abs_diff(cy) <= 2)
			.collect();
		near.sort_unstable();
		near.dedup();
		let near: Vec<usize> = near.into_iter().map(|m| m.2).collect();
		limit.work += 3 * near.len() as u64;
		if circle_continues(segs, &near, c, r, &pts) {
			continue;
		}

		let Some((at_e1, leaf_end)) = leaf(segs, &near, c, r, [e0, e1]) else { continue };
		let free_end = if at_e1 { e0 } else { e1 };
		// The same swing drawn twice (or found from both ends) counts once.
		let same_ends = |s: &Swing| (dist(s.free_end, e0) < 0.2 * r && dist(s.leaf_end, e1) < 0.2 * r) || (dist(s.free_end, e1) < 0.2 * r && dist(s.leaf_end, e0) < 0.2 * r);
		if out.iter().any(|s| dist(s.hinge, c) < 0.1 * r && (s.radius - r).abs() < 0.1 * r && same_ends(s)) {
			continue;
		}
		let xs = pts.iter().map(|p| p.0).chain([c.0, leaf_end.0]);
		let ys = pts.iter().map(|p| p.1).chain([c.1, leaf_end.1]);
		let (x0, x1) = xs.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
		let (y0, y1) = ys.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
		out.push(Swing { hinge: c, radius: r, leaf_end, free_end, sweep_deg: deg, bbox: (x0, y0, x1, y1) });
	}
	(out, !limit.hit)
}

/// Swings as doors: two leaves closing onto each other in one opening are a pair.
pub fn doors(swings: &[Swing]) -> Vec<Door> {
	let mut paired = vec![false; swings.len()];
	let mut out = Vec::new();
	for i in 0..swings.len() {
		if paired[i] {
			continue;
		}
		let a = &swings[i];
		let mate = (i + 1..swings.len()).find(|&j| {
			let b = &swings[j];
			!paired[j] && dist(a.free_end, b.free_end) < (0.15 * a.radius.min(b.radius)).max(1.5) && (dist(a.hinge, b.hinge) - a.radius - b.radius).abs() < 0.15 * (a.radius + b.radius)
		});
		let (bbox, leaves, radius) = match mate {
			Some(j) => {
				paired[j] = true;
				let b = &swings[j];
				((a.bbox.0.min(b.bbox.0), a.bbox.1.min(b.bbox.1), a.bbox.2.max(b.bbox.2), a.bbox.3.max(b.bbox.3)), 2, a.radius.max(b.radius))
			}
			None => (a.bbox, 1, a.radius),
		};
		out.push(Door { bbox, leaves, radius });
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A swing as CAD writes it: chord run for the arc, a thin leaf rectangle.
	fn swing(segs: &mut Vec<Seg>, hinge: Pt, r: f64, start_deg: f64, sweep_deg: f64, chords: usize) {
		let at = |deg: f64| (hinge.0 + r * deg.to_radians().cos(), hinge.1 + r * deg.to_radians().sin());
		for k in 0..chords {
			let (a, b) = (start_deg + sweep_deg * k as f64 / chords as f64, start_deg + sweep_deg * (k + 1) as f64 / chords as f64);
			segs.push((at(a), at(b)));
		}
		// Leaf along the end of the sweep, drawn as two long sides 2 pt apart.
		let end = at(start_deg + sweep_deg);
		let n = ((start_deg + sweep_deg).to_radians().sin() * 2.0, -(start_deg + sweep_deg).to_radians().cos() * 2.0);
		segs.push((hinge, end));
		segs.push(((hinge.0 + n.0, hinge.1 + n.1), (end.0 + n.0, end.1 + n.1)));
	}

	#[test]
	fn finds_swings_in_every_orientation() {
		let mut segs = Vec::new();
		let mut n = 0;
		for (k, start) in [0.0, 90.0, 180.0, 270.0].into_iter().enumerate() {
			for (m, dir) in [90.0, -90.0].into_iter().enumerate() {
				swing(&mut segs, (200.0 * k as f64, 200.0 * m as f64), 50.0, start, dir, 13);
				n += 1;
			}
		}
		let found = find_swings(&segs, (20.0, 100.0));
		assert_eq!(found.len(), n, "{found:?}");
		for s in &found {
			assert!((s.radius - 50.0).abs() < 0.5);
			assert!((s.bbox.2 - s.bbox.0 - 50.0).abs() < 3.0 && (s.bbox.3 - s.bbox.1 - 50.0).abs() < 3.0, "{s:?}");
		}
	}

	#[test]
	fn rejects_circles_corners_tags_and_bare_arcs() {
		let mut segs = Vec::new();
		// A light fixture: full circle with a cross through it.
		let c = (100.0, 100.0);
		for k in 0..24 {
			let (a, b) = ((k as f64 * 15.0).to_radians(), ((k + 1) as f64 * 15.0).to_radians());
			segs.push(((c.0 + 30.0 * a.cos(), c.1 + 30.0 * a.sin()), (c.0 + 30.0 * b.cos(), c.1 + 30.0 * b.sin())));
		}
		segs.push(((70.0, 100.0), (130.0, 100.0)));
		segs.push(((100.0, 70.0), (100.0, 130.0)));
		// A wall corner and a stair: straight lines only.
		segs.push(((300.0, 0.0), (300.0, 80.0)));
		segs.push(((300.0, 80.0), (380.0, 80.0)));
		for k in 0..10 {
			segs.push(((400.0, 10.0 * k as f64), (460.0, 10.0 * k as f64)));
		}
		// A hexagonal tag.
		for k in 0..6 {
			let (a, b) = ((k as f64 * 60.0).to_radians(), ((k + 1) as f64 * 60.0).to_radians());
			segs.push(((600.0 + 25.0 * a.cos(), 100.0 + 25.0 * a.sin()), (600.0 + 25.0 * b.cos(), 100.0 + 25.0 * b.sin())));
		}
		// A fixture drawn as four separate quarter arcs with a cross through it.
		let c = (1000.0, 100.0);
		for q in 0..4 {
			for k in 0..6 {
				let (a, b) = ((q as f64 * 90.0 + k as f64 * 15.0).to_radians(), (q as f64 * 90.0 + (k + 1) as f64 * 15.0).to_radians());
				let gap = if k == 5 { 0.97 } else { 1.0 };
				segs.push(((c.0 + 30.0 * a.cos(), c.1 + 30.0 * a.sin()), (c.0 + 30.0 * gap * b.cos(), c.1 + 30.0 * gap * b.sin())));
			}
		}
		segs.push(((970.0, 100.0), (1030.0, 100.0)));
		segs.push(((1000.0, 70.0), (1000.0, 130.0)));
		// A dashed turning circle with its diameter dimension broken for the text.
		let c = (1200.0, 100.0);
		for k in 0..36 {
			if k % 2 == 0 {
				let (a, b) = ((k as f64 * 10.0).to_radians(), ((k + 1) as f64 * 10.0).to_radians());
				segs.push(((c.0 + 45.0 * a.cos(), c.1 + 45.0 * a.sin()), (c.0 + 45.0 * b.cos(), c.1 + 45.0 * b.sin())));
			}
		}
		segs.push(((c.0 + 45.0 * 0.6, c.1 - 45.0 * 0.8), c));
		segs.push(((c.0 - 6.0, c.1 + 8.0), (c.0 - 45.0 * 0.6, c.1 + 45.0 * 0.8)));
		// A quarter arc with no leaf (a fillet, a revision cloud bump).
		for k in 0..10 {
			let (a, b) = ((k as f64 * 9.0).to_radians(), ((k + 1) as f64 * 9.0).to_radians());
			segs.push(((800.0 + 40.0 * a.cos(), 100.0 + 40.0 * a.sin()), (800.0 + 40.0 * b.cos(), 100.0 + 40.0 * b.sin())));
		}
		assert!(find_swings(&segs, (10.0, 100.0)).is_empty(), "{:?}", find_swings(&segs, (10.0, 100.0)));
	}

	#[test]
	fn radius_outside_the_door_range_is_not_a_door() {
		let mut segs = Vec::new();
		swing(&mut segs, (0.0, 0.0), 200.0, 0.0, 90.0, 20);
		swing(&mut segs, (500.0, 0.0), 5.0, 0.0, 90.0, 6);
		assert!(find_swings(&segs, (20.0, 100.0)).is_empty());
	}

	#[test]
	fn a_trimmed_swing_is_found_whatever_the_range() {
		// Chords 5 and 6 of 13 are missing (the arc passes behind a wall).
		let mut segs = Vec::new();
		swing(&mut segs, (300.0, 300.0), 50.0, 90.0, 90.0, 13);
		segs.remove(6);
		segs.remove(5);
		for range in [(20.0, 100.0), (8.0, 150.0), (4.0, 300.0), (9.9, 850.0)] {
			let found = find_swings(&segs, range);
			assert_eq!(found.len(), 1, "{range:?}");
			assert!((found[0].radius - 50.0).abs() < 0.5 && (found[0].sweep_deg - 90.0).abs() < 1.0, "{range:?} {found:?}");
		}
	}

	#[test]
	fn the_box_ahead_holds_every_end_a_run_can_hop_to() {
		// Points all over the disc: any that lies at an allowed turn is in the box.
		let b = (37.3, -12.9);
		for (k, turns) in [(-MAX_TURN, MAX_TURN), (0.0, MAX_TURN), (-MAX_TURN, 0.0)].into_iter().enumerate() {
			for h in 0..72 {
				let dir = (h as f64 * 5.0 + k as f64).to_radians();
				let a = (b.0 - dir.cos(), b.1 - dir.sin());
				let (x0, y0, x1, y1) = sector_box(b, dir, turns, 80.0);
				for i in 0..360 {
					for r in [0.5, 20.0, 79.0, 80.0] {
						let q = (b.0 + r * (i as f64).to_radians().cos(), b.1 + r * (i as f64).to_radians().sin());
						let t = turn(a, b, q);
						if t >= turns.0 && t <= turns.1 {
							assert!(q.0 >= x0 && q.0 <= x1 && q.1 >= y0 && q.1 <= y1, "turn {t} from heading {dir} at {q:?} is outside {:?}", (x0, y0, x1, y1));
						}
					}
				}
			}
		}
		// And it is no bigger than the quarter it faces.
		let (x0, y0, x1, y1) = sector_box((0.0, 0.0), 0.0, (-MAX_TURN, MAX_TURN), 100.0);
		assert!(x0 > -1.0 && x1 < 101.0 && y0 > -66.0 && y1 < 66.0, "{:?}", (x0, y0, x1, y1));
	}

	#[test]
	fn a_door_drawn_many_times_over_is_one_door() {
		// Overlaid xrefs: the same swing 500 times, some of them drawn backwards.
		let mut once = Vec::new();
		swing(&mut once, (100.0, 100.0), 50.0, 0.0, 90.0, 13);
		let mut segs = Vec::new();
		for k in 0..500 {
			segs.extend(once.iter().map(|s| if k % 2 == 0 { *s } else { (s.1, s.0) }));
		}
		assert_eq!(find_swings(&segs, (20.0, 100.0)), find_swings(&once, (20.0, 100.0)));
		assert_eq!(find_swings(&once, (20.0, 100.0)).len(), 1);
	}

	#[test]
	fn a_search_that_is_stopped_says_so() {
		let mut segs = Vec::new();
		for k in 0..20 {
			swing(&mut segs, (200.0 * k as f64, 0.0), 50.0, 0.0, 90.0, 13);
		}
		let (found, whole) = find_swings_until(&segs, (20.0, 100.0), &|| false);
		assert!(whole && found.len() == 20);
		// Stop comes after a few looks: what was found so far, marked as not everything.
		let asked = std::cell::Cell::new(0);
		let (found, whole) = find_swings_until(&segs, (20.0, 100.0), &|| {
			asked.set(asked.get() + 1);
			asked.get() > 60
		});
		assert!(!whole && found.len() < 20, "{}", found.len());
	}

	#[test]
	fn a_pair_of_leaves_is_one_door() {
		let mut segs = Vec::new();
		// Opening from x=0 to x=100 on y=0, leaves swing down (+y).
		swing(&mut segs, (0.0, 0.0), 50.0, 0.0, 90.0, 12);
		swing(&mut segs, (100.0, 0.0), 50.0, 180.0, -90.0, 12);
		let s = find_swings(&segs, (20.0, 100.0));
		assert_eq!(s.len(), 2);
		let d = doors(&s);
		assert_eq!(d.len(), 1);
		assert_eq!(d[0].leaves, 2);
	}
}
