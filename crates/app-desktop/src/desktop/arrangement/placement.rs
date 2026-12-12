// Leave enough shared edge to see the connection even when the canvas scales down.
const CONTACT_FRACTION: f32 = 0.15;
const EDGE_EPSILON: f32 = 0.005;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub(super) type Seam = ((f32, f32), (f32, f32));

impl Rect {
    fn right(self) -> f32 {
        self.x + self.width
    }

    fn bottom(self) -> f32 {
        self.y + self.height
    }

    fn valid(self) -> bool {
        [self.x, self.y, self.right(), self.bottom()]
            .into_iter()
            .all(f32::is_finite)
            && self.width >= 1.
            && self.height >= 1.
    }

    fn edge_span(self, edge: Edge) -> (f32, f32) {
        if edge.vertical() {
            (self.y, self.bottom())
        } else {
            (self.x, self.right())
        }
    }

    fn overlaps(self, other: Self) -> bool {
        overlap(self.x, self.right(), other.x, other.right()) > EDGE_EPSILON
            && overlap(self.y, self.bottom(), other.y, other.bottom()) > EDGE_EPSILON
    }

    fn touches(self, other: Self) -> bool {
        self.shared_edge(other).is_some()
    }

    // Respect existing monitor arrangements with short pointer crossings.
    // The larger snap target is for the new docking edge only.
    pub(super) fn shared_edge(self, other: Self) -> Option<Seam> {
        if overlap(self.x, self.right(), other.x, other.right()) >= 1. - EDGE_EPSILON
            && (same_edge(self.y, other.bottom()) || same_edge(self.bottom(), other.y))
        {
            let y = self.y.max(other.y);
            Some((
                (self.x.max(other.x), y),
                (self.right().min(other.right()), y),
            ))
        } else if overlap(self.y, self.bottom(), other.y, other.bottom()) >= 1. - EDGE_EPSILON
            && (same_edge(self.x, other.right()) || same_edge(self.right(), other.x))
        {
            let x = self.x.max(other.x);
            Some((
                (x, self.y.max(other.y)),
                (x, self.bottom().min(other.bottom())),
            ))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    fn vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Snap {
    pub rect: Rect,
    pub seam: Seam,
}

/// Finds a shared edge near the requested origin without moving any other
/// display. A legal placement connects every screen via a shared edge.
pub(super) fn nearest_snap(
    rects: &[Rect],
    moving: usize,
    desired: (f32, f32),
    preferred: Option<Edge>,
) -> Option<Snap> {
    let original = *rects.get(moving)?;
    if !desired.0.is_finite() || !desired.1.is_finite() || !rects.iter().all(|rect| rect.valid()) {
        return None;
    }

    let stationary: Vec<_> = rects
        .iter()
        .enumerate()
        .filter_map(|(index, &rect)| (index != moving).then_some(rect))
        .collect();
    if stationary.iter().enumerate().any(|(index, &rect)| {
        stationary[index + 1..]
            .iter()
            .any(|&other| rect.overlaps(other))
    }) {
        return None;
    }
    let groups = connected_groups(&stationary);
    let mut best = None;
    let mut best_distance = f32::INFINITY;
    for &anchor in &stationary {
        for edge in Edge::ALL {
            if preferred.is_some_and(|preferred| edge != preferred) {
                continue;
            }
            let fixed = match edge {
                Edge::Left => anchor.x - original.width,
                Edge::Right => anchor.right(),
                Edge::Top => anchor.y - original.height,
                Edge::Bottom => anchor.bottom(),
            };
            let (length, target) = if edge.vertical() {
                (original.height, desired.1)
            } else {
                (original.width, desired.0)
            };
            let (start, end) = anchor.edge_span(edge);
            let contact = minimum_contact(length, end - start);
            let min = start - (length - contact);
            let max = end - contact;
            if min > max {
                continue;
            }
            // A candidate can become legal where it clears a blocker or
            // touches another group. Both occur at an edge or contact limit.
            // Native desktop origins are integer points. Validate the snapped
            // position the OS will actually receive, including negative offsets.
            let offsets = [target.round().clamp(min, max), min, max]
                .into_iter()
                .chain(stationary.iter().flat_map(|&other| {
                    let (other_start, other_end) = other.edge_span(edge);
                    let contact = minimum_contact(length, other_end - other_start);
                    [
                        other_start - length,
                        other_end,
                        other_start - (length - contact),
                        other_end - contact,
                    ]
                }));

            for offset in offsets.filter(|offset| (min..=max).contains(offset)) {
                let (x, y) = if edge.vertical() {
                    (fixed, offset)
                } else {
                    (offset, fixed)
                };
                let distance = (x - desired.0).powi(2) + (y - desired.1).powi(2);
                if distance >= best_distance {
                    continue;
                }
                let rect = Rect { x, y, ..original };
                if stationary.iter().any(|&other| rect.overlaps(other))
                    || groups
                        .iter()
                        .any(|group| !group.iter().any(|&other| rect.touches(other)))
                {
                    continue;
                }
                let Some(seam) = rect.shared_edge(anchor) else {
                    continue;
                };
                best = Some(Snap { rect, seam });
                best_distance = distance;
            }
        }
    }
    best
}

fn connected_groups(rects: &[Rect]) -> Vec<Vec<Rect>> {
    let mut groups = Vec::new();
    let mut visited = vec![false; rects.len()];
    for (index, &rect) in rects.iter().enumerate() {
        if visited[index] {
            continue;
        }
        visited[index] = true;
        let mut group = vec![rect];
        let mut cursor = 0;
        while let Some(&next) = group.get(cursor) {
            for (index, &other) in rects.iter().enumerate() {
                if !visited[index] && next.touches(other) {
                    visited[index] = true;
                    group.push(other);
                }
            }
            cursor += 1;
        }
        groups.push(group);
    }
    groups
}

fn overlap(start: f32, end: f32, other_start: f32, other_end: f32) -> f32 {
    end.min(other_end) - start.max(other_start)
}

fn minimum_contact(a: f32, b: f32) -> f32 {
    (a.min(b) * CONTACT_FRACTION - EDGE_EPSILON).ceil().max(1.)
}

fn same_edge(a: f32, b: f32) -> bool {
    (a - b).abs() <= EDGE_EPSILON
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn snaps_to_the_nearest_edge_with_a_partial_offset() {
        let displays = [rect(0., 0., 200., 100.), rect(200., 20., 80., 60.)];
        let snap = nearest_snap(&displays, 1, (214., 31.), None).unwrap();

        assert_eq!(snap.rect, rect(200., 31., 80., 60.));
        assert_eq!(snap.seam, ((200., 31.), (200., 91.)));
    }

    #[test]
    fn snaps_in_whole_desktop_points_even_at_minimum_contact_and_negative_origins() {
        let displays = [rect(0., 0., 1512., 982.), rect(1512., 0., 2732., 2048.)];
        let snap = nearest_snap(&displays, 1, (-2728.4, -32.7), None).unwrap();
        assert_eq!((snap.rect.x, snap.rect.y), (-2732., -33.));
        let snap = nearest_snap(&displays, 1, (-2732., 982.), Some(Edge::Left)).unwrap();
        assert_eq!(snap.rect.y, 834.);
        assert!(snap.rect.touches(displays[0]));
    }

    #[test]
    fn existing_short_host_seam_does_not_force_the_extension_to_bridge_monitors() {
        let displays = [
            rect(0., 0., 200., 100.),
            rect(-100., 95., 100., 100.),
            rect(200., 0., 80., 60.),
        ];
        let snap = nearest_snap(&displays, 2, (205., 30.), None).unwrap();
        assert_eq!(snap.rect, rect(200., 30., 80., 60.));
    }

    #[test]
    fn a_preferred_edge_preserves_the_offset_along_that_edge() {
        let displays = [rect(0., 0., 200., 100.), rect(200., 20., 80., 60.)];
        let snap = nearest_snap(&displays, 1, (45., -55.), Some(Edge::Top)).unwrap();

        assert_eq!(snap.rect, rect(45., -60., 80., 60.));
        assert_eq!(snap.seam, ((45., 0.), (125., 0.)));
    }

    #[test]
    fn slides_to_the_end_of_an_obstructed_edge() {
        let displays = [
            rect(0., 0., 200., 100.),
            rect(200., 0., 80., 45.),
            rect(200., 45., 80., 50.),
        ];
        let snap = nearest_snap(&displays, 2, (200., 24.), Some(Edge::Right)).unwrap();

        assert_eq!(snap.rect, rect(200., 45., 80., 50.));
    }

    #[test]
    fn a_display_can_be_moved_only_if_its_neighbors_stay_connected() {
        let displays = [
            rect(0., 0., 100., 100.),
            rect(100., 0., 100., 100.),
            rect(200., 0., 100., 100.),
        ];

        assert!(nearest_snap(&displays, 1, (0., -100.), Some(Edge::Top)).is_none());
        let snap = nearest_snap(&displays, 1, (0., -100.), None).unwrap();
        assert_eq!(snap.rect, rect(100., -85., 100., 100.));
    }

    #[test]
    fn a_corner_snaps_to_a_visible_shared_edge() {
        let displays = [rect(0., 0., 100., 100.), rect(100., 30., 65., 60.)];
        let snap = nearest_snap(&displays, 1, (100., 100.), None).unwrap();

        assert_eq!(snap.rect, rect(100., 91., 65., 60.));
        assert_eq!(snap.seam, ((100., 91.), (100., 100.)));
    }

    #[test]
    fn cannot_place_a_screen_if_stationary_screens_already_overlap() {
        let displays = [
            rect(0., 0., 100., 100.),
            rect(75., 0., 100., 100.),
            rect(175., 20., 60., 60.),
        ];
        assert!(nearest_snap(&displays, 2, (175., 50.), None).is_none());
    }
}
