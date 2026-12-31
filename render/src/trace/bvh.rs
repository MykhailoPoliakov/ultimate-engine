//! Bounding volume hierarchies built with the binned surface area heuristic.
//! Used twice: per mesh over triangles, and per scene over instances.

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use ultimate_engine_core::Aabb;

/// Interior nodes have `count == 0` and children at `first` and `first + 1`;
/// leaves hold the items `first..first + count`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Node {
    pub min: [f32; 3],
    pub first: u32,
    pub max: [f32; 3],
    pub count: u32,
}

const BINS: usize = 16;
const LEAF: usize = 4;
/// Past this depth nodes are halved, which bounds the depth and therefore the
/// traversal stack in the shader.
const SAH_DEPTH: u32 = 16;

fn area(b: &Aabb) -> f32 {
    if b.is_empty() {
        return 0.0;
    }
    let s = b.size();
    s.x * s.y + s.y * s.z + s.z * s.x
}

#[derive(Clone, Copy)]
struct Bin {
    bounds: Aabb,
    count: usize,
}

/// Returns the nodes and the order items appear in the leaves.
pub fn build(items: &[Aabb]) -> (Vec<Node>, Vec<u32>) {
    let mut order: Vec<u32> = (0..items.len() as u32).collect();
    let mut nodes = vec![Node::default()];
    if items.is_empty() {
        return (nodes, order);
    }
    let centres: Vec<Vec3> = items.iter().map(Aabb::center).collect();
    let mut work = vec![(0usize, 0usize, items.len(), 0u32)];
    while let Some((node, start, end, depth)) = work.pop() {
        let bounds = order[start..end]
            .iter()
            .fold(Aabb::EMPTY, |b, &i| b.union(items[i as usize]));
        nodes[node].min = bounds.min.to_array();
        nodes[node].max = bounds.max.to_array();
        let count = end - start;
        let mid = if count <= 1 {
            None
        } else if depth >= SAH_DEPTH {
            (count > LEAF).then(|| halve(&mut order[start..end], &centres) + start)
        } else {
            split(&mut order[start..end], items, &centres, &bounds).map(|m| m + start)
        };
        let Some(mid) = mid else {
            nodes[node].first = start as u32;
            nodes[node].count = count as u32;
            continue;
        };
        let children = nodes.len();
        nodes.push(Node::default());
        nodes.push(Node::default());
        nodes[node].first = children as u32;
        nodes[node].count = 0;
        work.push((children, start, mid, depth + 1));
        work.push((children + 1, mid, end, depth + 1));
    }
    (nodes, order)
}

/// Median split along the widest axis.
fn halve(order: &mut [u32], centres: &[Vec3]) -> usize {
    let spread = Aabb::from_points(order.iter().map(|&i| centres[i as usize]));
    let size = spread.size();
    let axis = if size.x >= size.y && size.x >= size.z {
        0
    } else if size.y >= size.z {
        1
    } else {
        2
    };
    let mid = order.len() / 2;
    order.select_nth_unstable_by(mid, |&a, &b| {
        centres[a as usize][axis].total_cmp(&centres[b as usize][axis])
    });
    mid
}

/// Partitions by the cheapest of the binned planes, or `None` for a leaf.
fn split(order: &mut [u32], items: &[Aabb], centres: &[Vec3], bounds: &Aabb) -> Option<usize> {
    let count = order.len();
    let spread = Aabb::from_points(order.iter().map(|&i| centres[i as usize]));
    let bin_of = |i: u32, axis: usize| {
        let low = spread.min[axis];
        let width = spread.max[axis] - low;
        (((centres[i as usize][axis] - low) / width * BINS as f32) as usize).min(BINS - 1)
    };
    let mut best: Option<(f32, usize, usize)> = None;
    for axis in 0..3 {
        if spread.max[axis] - spread.min[axis] <= 0.0 {
            continue;
        }
        let mut bins = [Bin {
            bounds: Aabb::EMPTY,
            count: 0,
        }; BINS];
        for &i in order.iter() {
            let bin = &mut bins[bin_of(i, axis)];
            bin.bounds = bin.bounds.union(items[i as usize]);
            bin.count += 1;
        }
        // Sweep from the right so each plane's right side is known.
        let mut right = [(0.0f32, 0usize); BINS];
        let mut total = Aabb::EMPTY;
        let mut n = 0;
        for i in (1..BINS).rev() {
            total = total.union(bins[i].bounds);
            n += bins[i].count;
            right[i] = (area(&total), n);
        }
        let mut total = Aabb::EMPTY;
        let mut n = 0;
        for i in 1..BINS {
            total = total.union(bins[i - 1].bounds);
            n += bins[i - 1].count;
            let (right_area, right_count) = right[i];
            if n == 0 || right_count == 0 {
                continue;
            }
            let cost = area(&total) * n as f32 + right_area * right_count as f32;
            if best.is_none_or(|(c, _, _)| cost < c) {
                best = Some((cost, axis, i));
            }
        }
    }
    let Some((cost, axis, plane)) = best else {
        // All centres coincide.
        return (count > LEAF).then_some(count / 2);
    };
    // A split costs one extra node test.
    let parent = area(bounds);
    if count <= LEAF && parent * count as f32 <= cost + parent {
        return None;
    }
    let mut mid = 0;
    for i in 0..count {
        if bin_of(order[i], axis) < plane {
            order.swap(i, mid);
            mid += 1;
        }
    }
    Some(mid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        (*seed >> 8) as f32 / (1 << 24) as f32
    }

    fn point(seed: &mut u32) -> Vec3 {
        Vec3::new(random(seed), random(seed), random(seed)) * 10.0
    }

    fn hit(origin: Vec3, inverse: Vec3, b: &Aabb) -> bool {
        let t0 = (b.min - origin) * inverse;
        let t1 = (b.max - origin) * inverse;
        let near = t0.min(t1).max_element().max(0.0);
        near <= t0.max(t1).min_element()
    }

    #[test]
    fn traversal_finds_every_box_a_ray_touches_and_stays_shallow() {
        let mut seed = 7;
        let mut items: Vec<Aabb> = (0..2000)
            .map(|_| {
                let p = point(&mut seed);
                Aabb::new(p, p + Vec3::splat(random(&mut seed) * 0.2))
            })
            .collect();
        // A pile of identical boxes must still split.
        items.extend([Aabb::new(Vec3::ONE, Vec3::splat(1.1)); 100]);
        let (nodes, order) = build(&items);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert!(sorted.iter().enumerate().all(|(i, &v)| v == i as u32));

        for _ in 0..200 {
            let origin = point(&mut seed) - Vec3::splat(3.0);
            let inverse = (point(&mut seed) - origin).normalize().recip();
            let mut found = Vec::new();
            let mut stack = vec![(0usize, 1)];
            let mut deepest = 0;
            while let Some((i, depth)) = stack.pop() {
                let node = nodes[i];
                deepest = deepest.max(depth);
                if !hit(
                    origin,
                    inverse,
                    &Aabb::new(node.min.into(), node.max.into()),
                ) {
                    continue;
                }
                if node.count == 0 {
                    stack.push((node.first as usize, depth + 1));
                    stack.push((node.first as usize + 1, depth + 1));
                } else {
                    let range = node.first..node.first + node.count;
                    found.extend(
                        range
                            .map(|k| order[k as usize])
                            .filter(|&k| hit(origin, inverse, &items[k as usize])),
                    );
                }
            }
            found.sort_unstable();
            let expected: Vec<u32> = (0..items.len() as u32)
                .filter(|&i| hit(origin, inverse, &items[i as usize]))
                .collect();
            assert_eq!(found, expected);
            assert!(deepest <= 40, "depth {deepest}");
        }
    }
}
