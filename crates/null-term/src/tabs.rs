//! Which tab and pane the window shows, and where each pane goes.

use mux_protocol::{PaneId, SplitDir, SplitTree, Tab, TabId};

/// The window's tabs in the mux, plus what only the GUI knows: the active tab and each tab's focused pane.
#[derive(Default)]
pub struct Tabs {
    list: Vec<OpenTab>,
    active: usize,
}

pub struct OpenTab {
    pub id: TabId,
    pub layout: SplitTree,
    /// What the user calls it.
    pub name: Option<String>,
    pub focused: PaneId,
}

impl Tabs {
    pub fn list(&self) -> &[OpenTab] {
        &self.list
    }

    pub fn active(&self) -> Option<&OpenTab> {
        self.list.get(self.active)
    }

    /// Takes over the mux's layout. When the focused pane or active tab is gone, one next to it
    /// takes its place.
    pub fn update(&mut self, tabs: Vec<Tab>) {
        let active = self.active().map(|tab| tab.id);
        let old = std::mem::take(&mut self.list);
        self.list = tabs
            .into_iter()
            .map(|tab| {
                let Tab {
                    id, layout, name, ..
                } = tab;
                let panes = layout.panes();
                let focused = match old.iter().find(|tab| tab.id == id) {
                    Some(tab) if panes.contains(&tab.focused) => tab.focused,
                    Some(tab) => {
                        let before = tab.layout.panes();
                        let index = before.iter().position(|pane| *pane == tab.focused);
                        let index = index.unwrap_or(0).saturating_sub(1);
                        panes[index.min(panes.len() - 1)]
                    }
                    None => panes[0],
                };
                OpenTab {
                    id,
                    layout,
                    name,
                    focused,
                }
            })
            .collect();
        self.active = self
            .list
            .iter()
            .position(|tab| Some(tab.id) == active)
            .unwrap_or(self.active.min(self.list.len().saturating_sub(1)));
    }

    /// Returns false when no tab has this pane.
    pub fn focus(&mut self, pane: PaneId) -> bool {
        let found = self
            .list
            .iter()
            .position(|tab| tab.layout.panes().contains(&pane));
        if let Some(index) = found {
            self.active = index;
            self.list[index].focused = pane;
        }
        found.is_some()
    }

    /// The focused pane of each tab. Focusing them in this order brings back the active tab, whose
    /// pane is last.
    pub fn focused(&self) -> Vec<PaneId> {
        let active = self.active().map(|tab| tab.focused);
        let all = self.list.iter().map(|tab| tab.focused);
        all.filter(|pane| Some(*pane) != active)
            .chain(active)
            .collect()
    }

    /// Ignores an index past the last tab.
    pub fn activate(&mut self, index: usize) {
        if index < self.list.len() {
            self.active = index;
        }
    }

    /// Moves `step` tabs to the right, wrapping around.
    pub fn cycle(&mut self, step: isize) {
        if !self.list.is_empty() {
            let count = self.list.len() as isize;
            self.active = (self.active as isize + step).rem_euclid(count) as usize;
        }
    }
}

/// Part of the pane area, in fractions of its size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

/// The line between the two sides of a split.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Divider {
    pub dir: SplitDir,
    pub ratio: f32,
    /// What the split divides.
    pub area: Area,
}

impl Divider {
    /// The ratio that puts the line at this point of the pane area, keeping both sides visible.
    pub fn ratio_at(&self, x: f32, y: f32) -> f32 {
        let ratio = match self.dir {
            SplitDir::Right => (x - self.area.x) / self.area.width,
            SplitDir::Down => (y - self.area.y) / self.area.height,
        };
        ratio.clamp(0.05, 0.95)
    }
}

pub fn places(layout: &SplitTree) -> Vec<(PaneId, Area)> {
    arrange(layout).0
}

/// In the order of [`SplitTree::ratios`].
pub fn dividers(layout: &SplitTree) -> Vec<Divider> {
    arrange(layout).1
}

fn arrange(layout: &SplitTree) -> (Vec<(PaneId, Area)>, Vec<Divider>) {
    fn place(
        tree: &SplitTree,
        area: Area,
        places: &mut Vec<(PaneId, Area)>,
        dividers: &mut Vec<Divider>,
    ) {
        match tree {
            SplitTree::Pane(id) => places.push((*id, area)),
            SplitTree::Split {
                dir,
                ratio,
                first,
                second,
            } => {
                dividers.push(Divider {
                    dir: *dir,
                    ratio: *ratio,
                    area,
                });
                let (mut a, mut b) = (area, area);
                match dir {
                    SplitDir::Right => {
                        a.width *= ratio;
                        b.x += a.width;
                        b.width -= a.width;
                    }
                    SplitDir::Down => {
                        a.height *= ratio;
                        b.y += a.height;
                        b.height -= a.height;
                    }
                }
                place(first, a, places, dividers);
                place(second, b, places, dividers);
            }
        }
    }
    let whole = Area {
        x: 0.,
        y: 0.,
        width: 1.,
        height: 1.,
    };
    let (mut places, mut dividers) = (Vec::new(), Vec::new());
    place(layout, whole, &mut places, &mut dividers);
    (places, dividers)
}

/// The pane across the middle of that side of `pane`.
pub fn neighbour(layout: &SplitTree, pane: PaneId, side: Side) -> Option<PaneId> {
    /// Small enough to stay inside any pane worth looking at.
    const STEP: f32 = 1e-4;
    let places = places(layout);
    let (_, from) = places.iter().find(|(id, _)| *id == pane)?;
    let (mut x, mut y) = (from.x + from.width / 2., from.y + from.height / 2.);
    match side {
        Side::Left => x = from.x - STEP,
        Side::Right => x = from.x + from.width + STEP,
        Side::Up => y = from.y - STEP,
        Side::Down => y = from.y + from.height + STEP,
    }
    places
        .iter()
        .find(|(_, at)| {
            (at.x..at.x + at.width).contains(&x) && (at.y..at.y + at.height).contains(&y)
        })
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pane 1 on the left, 2 above 3 on the right.
    fn layout() -> SplitTree {
        let mut tree = SplitTree::Pane(1);
        assert!(tree.split(1, 2, SplitDir::Right, 0.5));
        assert!(tree.split(2, 3, SplitDir::Down, 0.25));
        tree
    }

    fn tab(id: TabId, layout: SplitTree) -> Tab {
        Tab {
            id,
            window: 1,
            layout,
            name: None,
        }
    }

    #[test]
    fn panes_fill_the_area() {
        let area = |x, y, width, height| Area {
            x,
            y,
            width,
            height,
        };
        assert_eq!(
            places(&layout()),
            [
                (1, area(0., 0., 0.5, 1.)),
                (2, area(0.5, 0., 0.5, 0.25)),
                (3, area(0.5, 0.25, 0.5, 0.75)),
            ]
        );
    }

    #[test]
    fn dividers_follow_the_pointer_within_their_split() {
        let layout = layout();
        let dividers = dividers(&layout);
        let ratios: Vec<_> = dividers.iter().map(|divider| divider.ratio).collect();
        assert_eq!(ratios, layout.ratios());
        assert_eq!(dividers[0].ratio_at(0.25, 0.9), 0.25);
        assert_eq!(dividers[1].ratio_at(0.1, 0.75), 0.75);
        assert_eq!(dividers[0].ratio_at(-1., 0.), 0.05);
        assert_eq!(dividers[1].ratio_at(0., 2.), 0.95);
    }

    #[test]
    fn neighbours_are_across_the_shared_edge() {
        let layout = layout();
        for (pane, side, expected) in [
            (1, Side::Right, Some(3)),
            (1, Side::Left, None),
            (1, Side::Down, None),
            (2, Side::Down, Some(3)),
            (2, Side::Left, Some(1)),
            (3, Side::Up, Some(2)),
            (3, Side::Right, None),
        ] {
            assert_eq!(neighbour(&layout, pane, side), expected, "{pane} {side:?}");
        }
    }

    #[test]
    fn focus_moves_next_door_when_panes_and_tabs_close() {
        let mut tabs = Tabs::default();
        tabs.update(vec![
            tab(10, layout()),
            tab(11, SplitTree::Pane(4)),
            tab(12, SplitTree::Pane(5)),
        ]);
        assert!(tabs.focus(3));
        assert!(!tabs.focus(99));
        tabs.update(vec![
            tab(10, layout().without(3).unwrap()),
            tab(11, SplitTree::Pane(4)),
            tab(12, SplitTree::Pane(5)),
        ]);
        assert_eq!(tabs.active().unwrap().focused, 2);

        // A tab closing in front does not change the active one.
        assert!(tabs.focus(4));
        tabs.update(vec![
            tab(11, SplitTree::Pane(4)),
            tab(12, SplitTree::Pane(5)),
        ]);
        assert_eq!(tabs.active().unwrap().id, 11);
        tabs.update(vec![tab(12, SplitTree::Pane(5))]);
        assert_eq!(tabs.active().unwrap().id, 12);
        tabs.update(Vec::new());
        assert!(tabs.active().is_none());
    }

    #[test]
    fn cycling_wraps_around() {
        let mut tabs = Tabs::default();
        tabs.cycle(1);
        tabs.update(vec![tab(1, SplitTree::Pane(1)), tab(2, SplitTree::Pane(2))]);
        tabs.cycle(-1);
        assert_eq!(tabs.active().unwrap().id, 2);
        tabs.cycle(1);
        assert_eq!(tabs.active().unwrap().id, 1);
        tabs.activate(5);
        assert_eq!(tabs.active().unwrap().id, 1);
    }
}
