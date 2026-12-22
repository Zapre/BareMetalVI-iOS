//! The camera a frame was drawn with, the camera between and beyond two frames, and the matrix
//! that carries a picture of one camera to another.
//!
//! Picture coordinates are 0 to 1 with (0, 0) at the top left. The camera's axes are the title's:
//! right, up and back (it looks along minus back), row vectors in a right-handed world.

/// A camera: its axes and place in the world, and its lens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub back: [f32; 3],
    pub eye: [f32; 3],
    /// Tangent of half the vertical field of view.
    pub tan_y: f32,
    pub aspect: f32,
    pub near: f32,
    pub far: f32,
}

/// Rows that carry `(u, v, 1, 1/distance)` of one camera's picture to another's `(u, v)`, as
/// `(row 0 / row 2, row 1 / row 2)`. The third row is the distance in the other camera over the
/// distance in the first: 0 or less is behind it.
pub type Rows = [[f32; 4]; 3];

pub(crate) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(crate) fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `a + b * s`.
pub(crate) fn add_scaled(a: [f32; 3], b: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] + b[0] * s, a[1] + b[1] * s, a[2] + b[2] * s]
}

type M3 = [[f64; 3]; 3];

fn transposed(m: &M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]))
}

fn times(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

fn apply(m: &M3, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| (0..3).map(|k| m[r][k] * v[k]).sum())
}

/// `[v]x`: the matrix of the cross product with `v`.
fn cross(v: [f64; 3]) -> M3 {
    [[0.0, -v[2], v[1]], [v[2], 0.0, -v[0]], [-v[1], v[0], 0.0]]
}

/// `a I + b [v]x + c v v^T`.
fn rodrigues(v: [f64; 3], a: f64, b: f64, c: f64) -> M3 {
    let k = cross(v);
    std::array::from_fn(|r| {
        std::array::from_fn(|q| f64::from(u8::from(r == q)) * a + b * k[r][q] + c * v[r] * v[q])
    })
}

/// `sin x / x`, `(1 - cos x) / x^2` and `(x - sin x) / x^3`, near 0 too.
fn series(x: f64) -> [f64; 3] {
    let q = x * x;
    if q < 1e-6 {
        return [1.0 - q / 6.0, 0.5 - q / 24.0, 1.0 / 6.0 - q / 120.0];
    }
    [x.sin() / x, (1.0 - x.cos()) / q, (x - x.sin()) / (q * x)]
}

/// The turn that `m` makes, as its axis times its angle in radians.
fn turn_of(m: &M3) -> [f64; 3] {
    let cos = ((m[0][0] + m[1][1] + m[2][2] - 1.0) * 0.5).clamp(-1.0, 1.0);
    let axis = [m[2][1] - m[1][2], m[0][2] - m[2][0], m[1][0] - m[0][1]];
    let sin = 0.5 * axis.iter().map(|x| x * x).sum::<f64>().sqrt();
    let angle = sin.atan2(cos);
    // `axis` is 2 sin(angle) long. A half turn has none: a cut, and callers take it as one.
    let scale = if sin < 1e-9 { 0.5 } else { 0.5 * angle / sin };
    axis.map(|x| x * scale)
}

impl View {
    /// The axes as columns: camera to world.
    fn axes(&self) -> M3 {
        std::array::from_fn(|r| [self.right[r], self.up[r], self.back[r]].map(f64::from))
    }

    /// Whether every number is finite, the axes are of length 1 and square to each other, and the
    /// lens is one: what a record read while the title writes it can fail.
    pub fn is_sound(&self) -> bool {
        let axes = [self.right, self.up, self.back];
        let square = [(0, 1), (0, 2), (1, 2)]
            .iter()
            .all(|&(a, b)| dot(axes[a], axes[b]).abs() < 0.01);
        let unit = axes.iter().all(|&a| (dot(a, a) - 1.0).abs() < 0.02);
        let handed = {
            let k = cross(self.right.map(f64::from));
            let made = apply(&k, self.up.map(f64::from));
            (0..3).all(|i| (made[i] - f64::from(self.back[i])).abs() < 0.03)
        };
        square
            && unit
            && handed
            && self.eye.iter().all(|x| x.is_finite() && x.abs() < 1e6)
            && self.tan_y.is_finite()
            && (0.02..5.0).contains(&self.tan_y)
            && (0.5..4.0).contains(&self.aspect)
            && self.near > 0.0
            && self.far > self.near
    }

    /// How far the camera turned from `self` to `other`, in radians.
    pub fn turned(&self, other: &View) -> f32 {
        let t = turn_of(&times(&other.axes(), &transposed(&self.axes())));
        t.iter().map(|x| x * x).sum::<f64>().sqrt() as f32
    }

    /// How far the camera moved from `self` to `other`.
    pub fn moved(&self, other: &View) -> f32 {
        let d = sub(other.eye, self.eye);
        dot(d, d).sqrt()
    }

    /// The camera at `t` on the way from `self` (0) to `other` (1), and before and beyond them: the
    /// one steady turn-and-move (a screw) that takes the one to the other. A camera going round a
    /// point at a steady rate stays on its circle, which a straight line between the two would cut.
    pub fn toward(&self, other: &View, t: f32) -> View {
        let from = self.axes();
        let turn = turn_of(&times(&other.axes(), &transposed(&from)));
        let angle = turn.iter().map(|x| x * x).sum::<f64>().sqrt();
        let step = sub(other.eye, self.eye).map(f64::from);
        // d = V(turn) u, with V = a I + b [turn]x + c turn turn^T; u is the steady velocity.
        // V^-1 = I - [turn]x / 2 + k turn turn^T - k angle^2 I, k = (1 - a / (2 b)) / angle^2.
        let [a, b, _] = series(angle);
        let k = if angle < 1e-3 {
            1.0 / 12.0
        } else {
            (1.0 - a / (2.0 * b)) / (angle * angle)
        };
        let u = apply(&rodrigues(turn, 1.0 - k * angle * angle, -0.5, k), step);
        let t64 = f64::from(t);
        let part = turn.map(|x| x * t64);
        let [a, b, c] = series(angle * t64);
        let axes = times(&rodrigues(part, (angle * t64).cos(), a, b), &from);
        let moved = apply(&rodrigues(part, a, b, c), u);
        let column = |c: usize| std::array::from_fn(|r| axes[r][c] as f32);
        let mix = |x: f32, y: f32| x + (y - x) * t.clamp(0.0, 1.0);
        View {
            right: column(0),
            up: column(1),
            back: column(2),
            eye: std::array::from_fn(|i| (f64::from(self.eye[i]) + moved[i] * t64) as f32),
            tan_y: mix(self.tan_y, other.tan_y),
            aspect: mix(self.aspect, other.aspect),
            near: other.near,
            far: other.far,
        }
    }

    /// The rows that carry this camera's picture to `to`'s ([`Rows`]).
    pub fn rows_to(&self, to: &View) -> Rows {
        self.rows_with(to, sub(self.eye, to.eye))
    }

    /// [`Self::rows_to`] for things that move `along` meanwhile (world units).
    pub fn rows_carried(&self, to: &View, along: [f32; 3]) -> Rows {
        self.rows_with(to, add_scaled(sub(self.eye, to.eye), along, 1.0))
    }

    fn rows_with(&self, to: &View, offset: [f32; 3]) -> Rows {
        let (tx, ty) = (self.tan_y * self.aspect, self.tan_y);
        // A point `(u, v)` lies along right (2u - 1) tx + up (1 - 2v) ty - back.
        let (axes, target) = ([self.right, self.up, self.back], [to.right, to.up, to.back]);
        let in_target = |axis: [f32; 3]| -> [f32; 4] {
            let [r, u, b] = axes.map(|a| dot(axis, a));
            [
                2.0 * tx * r,
                -2.0 * ty * u,
                ty * u - tx * r - b,
                dot(axis, offset),
            ]
        };
        let [x, y, z] = target.map(in_target);
        let (ox, oy) = (0.5 / (to.tan_y * to.aspect), 0.5 / to.tan_y);
        [
            std::array::from_fn(|i| x[i] * ox - 0.5 * z[i]),
            std::array::from_fn(|i| -y[i] * oy - 0.5 * z[i]),
            z.map(|v| -v),
        ]
    }

    /// One over the distance (along the view) of a value of the title's depth buffer, which holds
    /// 1 at the near plane and 0 at the far one: straight between the two.
    pub fn inverse_distance(&self, depth: f32) -> f32 {
        let (near, far) = (1.0 / self.near, 1.0 / self.far);
        far + depth * (near - far)
    }

    /// The point of the world at `(u, v)`, `distance` along the view.
    pub fn point(&self, uv: [f32; 2], distance: f32) -> [f32; 3] {
        let (tx, ty) = (self.tan_y * self.aspect, self.tan_y);
        let p = add_scaled(self.eye, self.right, (2.0 * uv[0] - 1.0) * tx * distance);
        let p = add_scaled(p, self.up, (1.0 - 2.0 * uv[1]) * ty * distance);
        add_scaled(p, self.back, -distance)
    }

    /// Where a point of the world is in the picture, and its distance along the view.
    pub fn project(&self, point: [f32; 3]) -> ([f32; 2], f32) {
        let v = sub(point, self.eye);
        let distance = -dot(v, self.back);
        let x = dot(v, self.right) / (distance * self.tan_y * self.aspect);
        let y = dot(v, self.up) / (distance * self.tan_y);
        ([0.5 + 0.5 * x, 0.5 - 0.5 * y], distance)
    }
}

/// `rows` applied to `(u, v)` at one over the distance `near`: where it is in the other picture, and
/// its distance there over its distance here (0 or less: behind the camera).
pub fn carry(rows: &Rows, uv: [f32; 2], near: f32) -> ([f32; 2], f32) {
    let at = |r: &[f32; 4]| r[0] * uv[0] + r[1] * uv[1] + r[2] + r[3] * near;
    let grown = at(&rows[2]);
    ([at(&rows[0]) / grown, at(&rows[1]) / grown], grown)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A camera at `eye` turned by `yaw` about the world's up and `pitch` up, in radians.
    pub(crate) fn camera(eye: [f32; 3], yaw: f32, pitch: f32) -> View {
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        // Yaw 0 looks along +y, z is up.
        let forward = [-sy * cp, cy * cp, sp];
        let right = [cy, sy, 0.0];
        let back = forward.map(|x| -x);
        let up = [
            back[1] * right[2] - back[2] * right[1],
            back[2] * right[0] - back[0] * right[2],
            back[0] * right[1] - back[1] * right[0],
        ];
        View {
            right,
            up,
            back,
            eye,
            tan_y: 0.42,
            aspect: 16.0 / 9.0,
            near: 0.1,
            far: 5000.0,
        }
    }

    fn close(a: [f32; 2], b: [f32; 2], by: f32) -> bool {
        (a[0] - b[0]).abs() < by && (a[1] - b[1]).abs() < by
    }

    #[test]
    fn a_camera_of_the_title_is_sound_and_a_torn_one_is_not() {
        let v = camera([1000.0, -2500.0, 30.0], 1.1, -0.2);
        assert!(v.is_sound());
        assert!(
            !View {
                eye: [f32::NAN, 0.0, 0.0],
                ..v
            }
            .is_sound()
        );
        assert!(
            !View {
                right: camera([0.0; 3], 0.4, 0.0).right,
                ..v
            }
            .is_sound()
        );
        assert!(
            !View {
                back: v.back.map(|x| -x),
                ..v
            }
            .is_sound(),
            "left-handed"
        );
        assert!(!View { tan_y: 0.0, ..v }.is_sound());
        assert!(
            !View {
                right: [0.0; 3],
                ..v
            }
            .is_sound()
        );
    }

    /// The rows agree with the way through the world: point of the first picture, seen by the second.
    #[test]
    fn the_rows_carry_a_picture_as_the_world_does() {
        let a = camera([1000.0, -2500.0, 30.0], 0.3, -0.1);
        let b = View {
            tan_y: 0.5,
            ..camera([1001.5, -2499.0, 30.4], 0.45, -0.02)
        };
        let rows = a.rows_to(&b);
        for uv in [[0.5, 0.5], [0.05, 0.1], [0.9, 0.8], [0.3, 0.95]] {
            for distance in [2.0, 7.5, 60.0, 4000.0] {
                let (want, seen) = b.project(a.point(uv, distance));
                assert!(seen > 0.0);
                let (got, grown) = carry(&rows, uv, 1.0 / distance);
                assert!(
                    close(got, want, 3e-4),
                    "{uv:?} at {distance}: {got:?}, not {want:?}"
                );
                assert!((grown - seen / distance).abs() < 1e-3);
            }
        }
        // To itself: nothing moves.
        assert!(close(
            carry(&a.rows_to(&a), [0.2, 0.7], 0.3).0,
            [0.2, 0.7],
            1e-6
        ));
        // Something that moves with the camera keeps its place whatever its distance.
        let on = View {
            eye: add_scaled(a.eye, a.back, -2.0),
            ..a
        };
        let along = sub(on.eye, a.eye);
        assert!(close(
            carry(&a.rows_carried(&on, along), [0.4, 0.6], 0.2).0,
            [0.4, 0.6],
            1e-4
        ));
        assert!(!close(
            carry(&a.rows_to(&on), [0.4, 0.6], 0.2).0,
            [0.4, 0.6],
            1e-2
        ));
    }

    /// The camera half way round a point is on the circle, a third beyond too, and the ends are
    /// the two cameras given.
    #[test]
    fn a_steady_orbit_stays_on_its_circle() {
        let pivot = [250.0f32, 80.0, 31.0];
        let around = |yaw: f32| {
            let v = camera([0.0; 3], yaw, -0.15);
            View {
                eye: add_scaled(pivot, v.back, 3.6),
                ..v
            }
        };
        let (a, b) = (around(0.7), around(0.7 + 0.116));
        for t in [-1.0f32, -0.5, 0.0, 0.25, 0.5, 1.0, 1.33, 2.0] {
            let (got, want) = (a.toward(&b, t), around(0.7 + 0.116 * t));
            assert!(
                got.moved(&want) < 2e-3,
                "at {t}: {} off its circle",
                got.moved(&want)
            );
            assert!(got.turned(&want) < 1e-4, "at {t}");
            assert!(got.is_sound());
        }
        assert!((a.turned(&b) - 0.116).abs() < 1e-4);
        // A straight line between the two would cut the circle.
        let straight = View {
            eye: std::array::from_fn(|i| (a.eye[i] + b.eye[i]) * 0.5),
            ..a
        };
        assert!(straight.moved(&around(0.7 + 0.058)) > 4e-3);
    }

    #[test]
    fn a_straight_move_and_a_standing_camera_need_no_turn() {
        let a = camera([10.0, 20.0, 3.0], 2.0, 0.1);
        let b = View {
            eye: [12.0, 21.0, 3.5],
            tan_y: 0.44,
            ..a
        };
        let mid = a.toward(&b, 0.5);
        assert!(
            mid.moved(&View {
                eye: [11.0, 20.5, 3.25],
                ..a
            }) < 1e-4
        );
        assert!((mid.tan_y - 0.43).abs() < 1e-6, "the lens goes along");
        assert_eq!(a.toward(&b, 1.5).tan_y, 0.44, "but not beyond the two");
        assert!(a.toward(&a, 0.7).moved(&a) < 1e-6);
        assert!(a.toward(&a, 0.7).turned(&a) < 1e-6);
    }

    #[test]
    fn depth_is_one_at_the_near_plane_and_nothing_at_the_far_one() {
        let v = camera([0.0; 3], 0.0, 0.0);
        assert!((1.0 / v.inverse_distance(1.0) - 0.1).abs() < 1e-5);
        assert!((1.0 / v.inverse_distance(0.0) - 5000.0).abs() < 1.0);
        // The title's own projection: A = far / (near - far), B = near A; its reversed depth of a
        // point at distance D is 1 - (B / D - A), and its shader takes D back as B / (A + 1 - d).
        let (a, b) = (v.far / (v.near - v.far), v.near * v.far / (v.near - v.far));
        for distance in [0.2f32, 3.0, 40.0, 900.0] {
            let d = 1.0 - (b / distance - a);
            let shader = b / (a + 1.0 - d);
            assert!((shader / distance - 1.0).abs() < 0.02);
            assert!(
                (1.0 / v.inverse_distance(d) / distance - 1.0).abs() < 0.02,
                "{distance}"
            );
        }
    }
}
