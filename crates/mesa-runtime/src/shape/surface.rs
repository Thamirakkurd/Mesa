//! From a field to a surface. The field tells for a point in space whether it is inside the
//! thing. It is measured everywhere on a coarse grid, and on a fine one only near the surface.

/// Half the side of the cube that the shape is in.
const HALF: f32 = 1.005;
/// Cells along one side of the fine grid.
const CELLS: usize = 256;
const COARSE: usize = CELLS / 2;
const SIDE: usize = CELLS + 1;
/// Smaller pieces than this part of the biggest one are dust.
const DUST: usize = 50;
const NONE: u32 = u32::MAX;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Mesh {
    pub points: Vec<[f32; 3]>,
    /// Seen from outside, the corners go against the clock.
    pub faces: Vec<[u32; 3]>,
}

pub struct Field {
    values: Vec<f32>,
    known: Vec<bool>,
}

/// The number of a point in the grid. The next one along x, y and z is this much further.
const STEP: [usize; 3] = [SIDE * SIDE, SIDE, 1];

fn number(at: [usize; 3]) -> usize {
    at[0] * STEP[0] + at[1] * STEP[1] + at[2]
}

fn cell(at: [usize; 3]) -> usize {
    (at[0] * CELLS + at[1]) * CELLS + at[2]
}

fn grid(side: usize) -> impl Iterator<Item = [usize; 3]> {
    (0..side).flat_map(move |x| (0..side).flat_map(move |y| (0..side).map(move |z| [x, y, z])))
}

impl Field {
    pub fn new() -> Self {
        Self {
            values: vec![0.0; SIDE * SIDE * SIDE],
            known: vec![false; SIDE * SIDE * SIDE],
        }
    }

    /// The points of the coarse grid.
    pub fn everywhere(&mut self) -> Vec<u32> {
        let coarse = grid(COARSE + 1).map(|at| number(at.map(|along| along * 2)));
        coarse.filter_map(|point| self.want(point)).collect()
    }

    /// The fine points around each coarse cell that the surface goes through, or goes by.
    pub fn near_the_surface(&mut self) -> Vec<u32> {
        let mut near = vec![false; COARSE * COARSE * COARSE];
        for at in grid(COARSE) {
            let corner = number(at.map(|along| along * 2));
            if !self.is_mixed(corner, 2) {
                continue;
            }
            let around = at.map(|along| along.saturating_sub(1)..(along + 2).min(COARSE));
            for x in around[0].clone() {
                for y in around[1].clone() {
                    for z in around[2].clone() {
                        near[(x * COARSE + y) * COARSE + z] = true;
                    }
                }
            }
        }
        let mut wanted = Vec::new();
        for (at, _) in grid(COARSE).zip(near).filter(|(_, is_near)| *is_near) {
            for more in grid(3) {
                let point = number([0, 1, 2].map(|axis| at[axis] * 2 + more[axis]));
                wanted.extend(self.want(point));
            }
        }
        wanted
    }

    /// Each point is asked for once.
    fn want(&mut self, point: usize) -> Option<u32> {
        let is_new = !std::mem::replace(&mut self.known[point], true);
        is_new.then_some(point as u32)
    }

    /// Where these points are, three numbers for each.
    pub fn places(points: &[u32]) -> Vec<f32> {
        let place = |along: usize| along as f32 / CELLS as f32 * 2.0 * HALF - HALF;
        let places = points.iter().flat_map(|&point| {
            let point = point as usize;
            [point / STEP[0], point / STEP[1] % SIDE, point % SIDE].map(place)
        });
        places.collect()
    }

    pub fn set(&mut self, points: &[u32], values: &[f32]) {
        for (&point, &value) in points.iter().zip(values) {
            self.values[point as usize] = value;
        }
    }

    /// Whether the surface goes through the cell with this first corner.
    fn is_mixed(&self, corner: usize, size: usize) -> bool {
        let first = self.values[corner] < 0.0;
        (1..8).any(|other| (self.values[corner + offset(other, size)] < 0.0) != first)
    }

    /// One point in each cell that the surface goes through, and a face across each edge that it
    /// cuts ("surface nets"). That gives even triangles without steps.
    pub fn surface(self) -> Result<Mesh, String> {
        // The corners of the cube are outside. Whether that is above or below zero is known then.
        let ends = [0, CELLS];
        let low = (0..8_usize).filter(|corner| {
            let at = [(corner >> 2) & 1, (corner >> 1) & 1, corner & 1].map(|end| ends[end]);
            self.values[number(at)] < 0.0
        });
        let is_low_outside = low.count() > 4;
        let is_inside = |point: usize| (self.values[point] < 0.0) != is_low_outside;

        let mut mesh = Mesh::default();
        let mut point_of = vec![NONE; CELLS * CELLS * CELLS];
        for at in grid(CELLS) {
            let corner = number(at);
            let is_known = (0..8).all(|other| self.known[corner + offset(other, 1)]);
            if is_known && self.is_mixed(corner, 1) {
                point_of[cell(at)] = mesh.points.len() as u32;
                mesh.points.push(self.middle(at));
            }
        }
        for at in grid(SIDE) {
            let from = number(at);
            for (axis, step) in STEP.into_iter().enumerate() {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let is_edge = at[axis] < CELLS && at[u] > 0 && at[v] > 0;
                if !is_edge || at[u] == CELLS || at[v] == CELLS {
                    continue;
                }
                let to = from + step;
                if !self.known[from] || !self.known[to] || is_inside(from) == is_inside(to) {
                    continue;
                }
                let around = [(1, 1), (0, 1), (0, 0), (1, 0)].map(|(back_u, back_v)| {
                    let mut near = at;
                    near[u] -= back_u;
                    near[v] -= back_v;
                    point_of[cell(near)]
                });
                if around.contains(&NONE) {
                    continue;
                }
                let [a, b, c, d] = around;
                let halves = match is_inside(from) {
                    true => [[a, b, c], [a, c, d]],
                    false => [[a, c, b], [a, d, c]],
                };
                mesh.faces.extend(halves);
            }
        }
        if mesh.faces.is_empty() {
            return Err("No shape came out of this picture".to_owned());
        }
        Ok(mesh.without_dust())
    }

    /// The middle of the places where the surface cuts the edges of this cell.
    fn middle(&self, at: [usize; 3]) -> [f32; 3] {
        let corner = number(at);
        let mut sum = [0.0; 3];
        let mut cuts = 0.0;
        for first in 0..8_usize {
            for axis in 0..3 {
                let bit = 4 >> axis;
                if first & bit != 0 {
                    continue;
                }
                let here = self.values[corner + offset(first, 1)];
                let there = self.values[corner + offset(first | bit, 1)];
                if (here < 0.0) == (there < 0.0) {
                    continue;
                }
                let along = [(first >> 2) & 1, (first >> 1) & 1, first & 1];
                for (part, sum) in sum.iter_mut().enumerate() {
                    *sum += along[part] as f32;
                }
                sum[axis] += (here / (here - there)).clamp(0.0, 1.0);
                cuts += 1.0;
            }
        }
        [0, 1, 2]
            .map(|axis| (at[axis] as f32 + sum[axis] / cuts) / CELLS as f32 * 2.0 * HALF - HALF)
    }
}

/// From the first corner of a cell to another. The bits say along which axes: x, y, z.
fn offset(corner: usize, size: usize) -> usize {
    let along = |bit: usize, axis: usize| {
        if corner & bit != 0 {
            STEP[axis] * size
        } else {
            0
        }
    };
    along(4, 0) + along(2, 1) + along(1, 2)
}

impl Mesh {
    /// Leave out what floats around the thing.
    fn without_dust(self) -> Self {
        let mut leads_to: Vec<u32> = (0..self.points.len() as u32).collect();
        for face in &self.faces {
            for other in &face[1..] {
                let (one, two) = (root(&mut leads_to, face[0]), root(&mut leads_to, *other));
                leads_to[one as usize] = two;
            }
        }
        let mut size = vec![0_usize; self.points.len()];
        let pieces: Vec<u32> = self
            .faces
            .iter()
            .map(|face| root(&mut leads_to, face[0]))
            .collect();
        for &piece in &pieces {
            size[piece as usize] += 1;
        }
        let biggest = size.iter().copied().max().unwrap_or(0);
        let mut new = vec![NONE; self.points.len()];
        let mut clean = Self::default();
        for (face, piece) in self.faces.iter().zip(pieces) {
            if size[piece as usize] * DUST < biggest {
                continue;
            }
            clean.faces.push(face.map(|old| {
                let old = old as usize;
                if new[old] == NONE {
                    new[old] = clean.points.len() as u32;
                    clean.points.push(self.points[old]);
                }
                new[old]
            }));
        }
        clean
    }

    /// Which way the surface looks at each point.
    pub fn normals(&self) -> Vec<[f32; 3]> {
        let mut normals = vec![[0.0_f32; 3]; self.points.len()];
        for face in &self.faces {
            let [a, b, c] = face.map(|corner| self.points[corner as usize]);
            let along = |to: [f32; 3]| [to[0] - a[0], to[1] - a[1], to[2] - a[2]];
            let (one, two) = (along(b), along(c));
            let across = [
                one[1] * two[2] - one[2] * two[1],
                one[2] * two[0] - one[0] * two[2],
                one[0] * two[1] - one[1] * two[0],
            ];
            for corner in face {
                for (sum, part) in normals[*corner as usize].iter_mut().zip(across) {
                    *sum += part;
                }
            }
        }
        for normal in &mut normals {
            let length = normal.iter().map(|part| part * part).sum::<f32>().sqrt();
            *normal = match length > 0.0 {
                true => normal.map(|part| part / length),
                false => [0.0, 1.0, 0.0],
            };
        }
        normals
    }
}

/// The one that stands for the whole piece. The way there gets shorter each time.
fn root(leads_to: &mut [u32], mut one: u32) -> u32 {
    while leads_to[one as usize] != one {
        let next = leads_to[leads_to[one as usize] as usize];
        leads_to[one as usize] = next;
        one = next;
    }
    one
}
