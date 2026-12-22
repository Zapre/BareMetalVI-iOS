//! Whether the camera read from the title is the one it drew its picture with. The title's motion
//! vectors tell: across the picture, the world moves as the camera says. The camera is believed only
//! after it explained them, and no longer when it does not; pictures are then carried by the motion
//! vectors alone, in a straight line. They tell as well how far away the thing is that the camera
//! follows ([`Fit::follow`]).

use super::warp::{Flow, Warp};

/// Median movements across the picture in one frame of the title, in texels of its planes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// How far things moved.
    pub moved: f32,
    /// How much of that the camera leaves unexplained.
    pub left: f32,
    /// How far away what goes along with the camera is (metres), if it shows.
    pub follow: Option<f32>,
}

/// The rows of the flow texture looked at.
pub const ROWS: usize = 4;

/// The `i`th of them in a texture `height` high: away from the sky and the ground at its feet.
pub fn row(i: usize, height: usize) -> usize {
    (i + 2) * height / (ROWS + 3)
}

/// What lies farther than this (one over the distance) is sky, which has no motion vectors.
const SKY: f32 = 5.0e-4;
/// Below this the picture says nothing about the camera.
const MOVED: f32 = 2.0;
/// Fewer texels than this say nothing either.
const FEW: usize = 64;
/// What the camera follows is near the middle of the picture (between these two, from the left) and
/// not farther than this (metres), and has at least so many of the texels looked at. That it goes
/// along with the camera explains their movements to half a texel, and that it stands in the world
/// does not to twice as much.
const MIDDLE: [f32; 2] = [0.3, 0.7];
const FAR: f32 = 12.0;
const FEW_FOLLOWED: usize = 8;
const EXPLAINED: f32 = 0.5;

fn median(v: &mut [f32]) -> f32 {
    let middle = v.len() / 2;
    *v.select_nth_unstable_by(middle, f32::total_cmp).1
}

/// Compares the camera's way to the frame before, `judged`, with the movements in `texels` (points
/// of the picture and their flows, made with the way `used`) of planes of `size`.
pub fn fit(
    texels: impl Iterator<Item = ([f32; 2], Flow)>,
    size: [i32; 2],
    used: &Warp,
    judged: &Warp,
) -> Option<Fit> {
    let apart = |a: [f32; 2], b: [f32; 2]| {
        ((a[0] - b[0]) * size[0] as f32).hypot((a[1] - b[1]) * size[1] as f32)
    };
    let (mut moved, mut left, mut followed) = (Vec::new(), Vec::new(), Vec::new());
    for (p, flow) in texels.filter(|t| t.1.near > SKY) {
        // `flow` took the camera's part out: where the title says the point was.
        let (at, _) = used.camera(p, flow);
        let was = [at[0] - flow.own[0], at[1] - flow.own[1]];
        let best = [0.0, 1.0].map(|along| {
            let (at, _) = judged.camera(p, Flow { along, ..flow });
            apart(at, was)
        });
        moved.push(apart(p, was));
        left.push(best[0].min(best[1]));
        let along = best[1] < EXPLAINED && best[0] > 2.0 * EXPLAINED;
        if along && flow.near * FAR > 1.0 && (MIDDLE[0]..MIDDLE[1]).contains(&p[0]) {
            followed.push(1.0 / flow.near);
        }
    }
    (moved.len() >= FEW).then(|| Fit {
        moved: median(&mut moved),
        left: median(&mut left),
        follow: (followed.len() >= FEW_FOLLOWED).then(|| median(&mut followed)),
    })
}

/// Whether the camera is believed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Trust {
    pub believed: bool,
    /// Pictures in a row that say otherwise.
    against: u32,
}

impl Trust {
    /// Two pictures in a row change its mind.
    pub fn judge(&mut self, fit: Fit) {
        if fit.moved < MOVED {
            return;
        }
        let explained = if self.believed {
            fit.left <= 0.5 + 0.3 * fit.moved
        } else {
            fit.left <= 0.25 + 0.1 * fit.moved
        };
        self.against = if explained == self.believed {
            0
        } else {
            self.against + 1
        };
        if self.against >= 2 {
            *self = Trust {
                believed: explained,
                against: 0,
            };
        }
    }
}

/// A 16-bit float, as the flow texture holds them.
pub fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let (exponent, fraction) = (i32::from(bits >> 10 & 31), f32::from(bits & 1023) / 1024.0);
    sign * match exponent {
        0 => fraction * 2.0f32.powi(-14),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + fraction) * 2.0f32.powi(e - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::super::view::tests::camera;
    use super::super::view::{View, add_scaled};
    use super::super::warp::flow;
    use super::*;

    const SIZE: [i32; 2] = [640, 360];

    /// Points of the ground and of a wall seen from `now`, with the flows the title's motion vectors
    /// give between the cameras `was` and `now` it drew with, made with the way `used`.
    fn texels(now: &View, was: &View, used: &Warp) -> Vec<([f32; 2], Flow)> {
        let mut all = vec![];
        for y in 0..18 {
            for x in 0..32 {
                let p = [(x as f32 + 0.5) / 32.0, (y as f32 + 0.5) / 18.0];
                let distance = if y > 10 { 60.0 / (y - 9) as f32 } else { 40.0 };
                let (at, _) = was.project(now.point(p, distance));
                let motion = [at[0] - p[0], at[1] - p[1]];
                all.push((p, flow(used, p, Some(motion), 1.0 / distance)));
            }
        }
        // Sky.
        all.extend((0..200).map(|i| ([i as f32 / 200.0, 0.1], Flow::default())));
        all
    }

    /// The right camera explains the motion vectors, whichever way the flows were made; the camera of
    /// a frame later or earlier does not, when the turn changes.
    #[test]
    fn the_right_camera_explains_the_motion_vectors() {
        let turns = [0.0, 0.02, 0.09, 0.20f32];
        let views = turns.map(|t| camera([0.3 * t * 10.0, 0.0, 2.0], t, 0.0));
        let way = |now: usize, was: usize| Warp::new(&views[now], &views[was], -1.0, 4.0);
        for used in [way(2, 1), Warp::straight(-1.0)] {
            let seen = texels(&views[2], &views[1], &used);
            let right = fit(seen.iter().copied(), SIZE, &used, &way(2, 1)).expect("enough");
            assert!(right.moved > 20.0 && right.left < 0.05, "{right:?}");
            for wrong in [way(3, 2), way(1, 0)] {
                let other = fit(seen.iter().copied(), SIZE, &used, &wrong).expect("enough");
                assert!(other.left > 0.3 * other.moved + 0.5, "{other:?}");
            }
        }
        let sky = [([0.5, 0.1], Flow::default()); 100];
        assert_eq!(fit(sky.into_iter(), SIZE, &way(2, 1), &way(2, 1)), None);
    }

    /// Somebody 2.7 m away walks along before the camera, and a wall beside them goes along too.
    #[test]
    fn what_the_camera_follows_is_as_far_as_its_texels() {
        let views = [0.0, 1.0f32].map(|t| camera([0.4 * t, 0.1 * t, 2.0], 0.0, 0.0));
        let step = [0.4, 0.1, 0.0];
        let way = Warp::new(&views[1], &views[0], -1.0, 4.0);
        let mut seen = texels(&views[1], &views[0], &way);
        let world = fit(seen.iter().copied(), SIZE, &way, &way).expect("enough");
        assert_eq!(world.follow, None, "nothing but the world");
        let mut add = |x: f32, distance: f32| {
            let p = [x, 0.4];
            let was = add_scaled(views[1].point(p, distance), step, -1.0);
            let (at, _) = views[0].project(was);
            let motion = [at[0] - p[0], at[1] - p[1]];
            seen.push((p, flow(&way, p, Some(motion), 1.0 / distance)));
        };
        (0..20).for_each(|i| add(0.45 + 0.005 * i as f32, 2.7));
        (0..30).for_each(|i| add(0.05 + 0.005 * i as f32, 9.0));
        let fit = fit(seen.iter().copied(), SIZE, &way, &way).expect("enough");
        assert!(fit.left < 0.05);
        assert!(
            fit.follow.is_some_and(|f| (f - 2.7).abs() < 0.01),
            "{fit:?}"
        );
    }

    #[test]
    fn two_pictures_in_a_row_change_its_mind() {
        let (good, bad) = (
            Fit {
                moved: 20.0,
                left: 0.1,
                follow: None,
            },
            Fit {
                moved: 20.0,
                left: 9.0,
                follow: None,
            },
        );
        let still = Fit {
            moved: 0.2,
            left: 0.2,
            follow: None,
        };
        let mut t = Trust::default();
        let mut after = |fits: &[Fit]| {
            fits.iter().for_each(|&f| t.judge(f));
            t.believed
        };
        assert!(!after(&[good, bad, good, still]));
        assert!(after(&[good]), "a still picture between them says nothing");
        assert!(after(&[bad, good, bad, still]));
        assert!(!after(&[bad]));
        assert!(!after(&[bad, bad, bad]));
    }

    #[test]
    fn halves_are_read() {
        for (bits, value) in [
            (0x0000, 0.0),
            (0x3c00, 1.0),
            (0xbc00, -1.0),
            (0x3555, 0.333_251_95),
            (0x0001, 5.960_464_5e-8),
            (0x7bff, 65504.0),
            (0x7c00, f32::INFINITY),
        ] {
            assert_eq!(half(bits), value, "{bits:#x}");
        }
        assert!(half(0x7e00).is_nan());
    }
}
