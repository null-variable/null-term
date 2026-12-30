//! How the panes of a tab share its space.

use crate::PaneId;
use serde::{Deserialize, Serialize};

pub type TabId = u64;
/// A window lasts as long as it has tabs.
pub type WindowId = u64;
/// The window of the quick terminal. Unlike others, clients can open it by this id, and a new GUI
/// recognizes it.
pub const QUICK_WINDOW: WindowId = 0;

/// Splits inside one another. Trees are walked recursively, so a message must not be able to
/// nest them deeply enough to exhaust the stack.
const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Tab {
    pub id: TabId,
    pub window: WindowId,
    pub layout: SplitTree,
    /// What the user calls it, instead of the title of its program.
    pub name: Option<String>,
}

/// How a window looked when its GUI restarted, for the next GUI to open it the same way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct WindowState {
    pub id: WindowId,
    /// The system's number for the display, which `bounds` can be relative to.
    pub display: Option<u64>,
    pub mode: WindowMode,
    /// Left, top, width and height, which a maximized or full-screen window returns to.
    pub bounds: [f32; 4],
    /// The focused pane of each tab, with the active tab's last.
    pub focused: Vec<PaneId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum WindowMode {
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(try_from = "Vec<Node>", into = "Vec<Node>")]
pub enum SplitTree {
    Pane(PaneId),
    Split {
        dir: SplitDir,
        /// Share of the space the first side gets, between 0 and 1.
        ratio: f32,
        first: Box<SplitTree>,
        second: Box<SplitTree>,
    },
}

/// A tree is sent as its nodes, each split followed by its first and then its second side.
#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
enum Node {
    Pane(PaneId),
    Split { dir: SplitDir, ratio: f32 },
}

impl From<SplitTree> for Vec<Node> {
    fn from(tree: SplitTree) -> Self {
        fn add(tree: SplitTree, nodes: &mut Vec<Node>) {
            match tree {
                SplitTree::Pane(id) => nodes.push(Node::Pane(id)),
                SplitTree::Split {
                    dir,
                    ratio,
                    first,
                    second,
                } => {
                    nodes.push(Node::Split { dir, ratio });
                    add(*first, nodes);
                    add(*second, nodes);
                }
            }
        }
        let mut nodes = Vec::new();
        add(tree, &mut nodes);
        nodes
    }
}

impl TryFrom<Vec<Node>> for SplitTree {
    type Error = &'static str;

    fn try_from(nodes: Vec<Node>) -> Result<Self, Self::Error> {
        const INCOMPLETE: &str = "a split is missing a side";
        // Read backwards, both sides are ready when their split comes up.
        let mut ready: Vec<(Self, usize)> = Vec::new();
        for node in nodes.into_iter().rev() {
            let next = match node {
                Node::Pane(id) => (Self::Pane(id), 0),
                Node::Split { dir, ratio } => {
                    let (first, first_depth) = ready.pop().ok_or(INCOMPLETE)?;
                    let (second, second_depth) = ready.pop().ok_or(INCOMPLETE)?;
                    let depth = first_depth.max(second_depth) + 1;
                    if depth > MAX_DEPTH {
                        return Err("splits are nested too deeply");
                    }
                    let tree = Self::Split {
                        dir,
                        ratio,
                        first: Box::new(first),
                        second: Box::new(second),
                    };
                    (tree, depth)
                }
            };
            ready.push(next);
        }
        match (ready.pop(), ready.pop()) {
            (Some((tree, _)), None) => Ok(tree),
            _ => Err("not a single tree"),
        }
    }
}

/// Where the second side goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum SplitDir {
    Right,
    Down,
}

impl SplitTree {
    /// Panes from left to right and top to bottom.
    pub fn panes(&self) -> Vec<PaneId> {
        match self {
            Self::Pane(id) => vec![*id],
            Self::Split { first, second, .. } => [first.panes(), second.panes()].concat(),
        }
    }

    /// The share of each split's first side, with a split before the ones inside it.
    pub fn ratios(&self) -> Vec<f32> {
        match self {
            Self::Pane(_) => Vec::new(),
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => [vec![*ratio], first.ratios(), second.ratios()].concat(),
        }
    }

    /// Changes one of [`Self::ratios`]. Ignores an index past the last one.
    pub fn set_ratio(&mut self, index: usize, new: f32) {
        if let Self::Split {
            ratio,
            first,
            second,
            ..
        } = self
        {
            let in_first = first.ratios().len();
            match index {
                0 => *ratio = new,
                _ if index <= in_first => first.set_ratio(index - 1, new),
                _ => second.set_ratio(index - 1 - in_first, new),
            }
        }
    }

    /// Puts `new` beside `pane`. Returns false when `pane` is not in this tree, or too many splits
    /// surround it.
    pub fn split(&mut self, pane: PaneId, new: PaneId, dir: SplitDir, ratio: f32) -> bool {
        self.split_within(MAX_DEPTH, pane, new, dir, ratio)
    }

    fn split_within(
        &mut self,
        depth: usize,
        pane: PaneId,
        new: PaneId,
        dir: SplitDir,
        ratio: f32,
    ) -> bool {
        match self {
            Self::Pane(id) if *id == pane && depth > 0 => {
                *self = Self::Split {
                    dir,
                    ratio,
                    first: Box::new(Self::Pane(pane)),
                    second: Box::new(Self::Pane(new)),
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split { first, second, .. } => {
                let depth = depth - 1;
                first.split_within(depth, pane, new, dir, ratio)
                    || second.split_within(depth, pane, new, dir, ratio)
            }
        }
    }

    /// The tree without `pane`, whose neighbour takes over its space. `None` when nothing is left.
    pub fn without(self, pane: PaneId) -> Option<Self> {
        match self {
            Self::Pane(id) => (id != pane).then_some(self),
            Self::Split {
                dir,
                ratio,
                first,
                second,
            } => match (first.without(pane), second.without(pane)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    dir,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (first, second) => first.or(second),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_pane_gives_its_space_to_the_neighbour() {
        let mut tree = SplitTree::Pane(1);
        assert!(tree.split(1, 2, SplitDir::Right, 0.5));
        let before = tree.clone();
        assert!(tree.split(2, 3, SplitDir::Down, 0.3));
        assert_eq!(tree.panes(), [1, 2, 3]);
        assert!(!tree.split(9, 4, SplitDir::Down, 0.5));
        assert_eq!(tree.panes(), [1, 2, 3]);

        assert_eq!(tree.clone().without(3), Some(before));
        assert_eq!(tree.clone().without(9), Some(tree.clone()));
        let rest = tree.without(1).unwrap();
        assert_eq!(rest.panes(), [2, 3]);
        assert_eq!(rest.without(2).unwrap().without(3), None);
    }

    #[test]
    fn ratios_are_changed_by_position() {
        let mut tree = SplitTree::Pane(1);
        assert!(tree.split(1, 2, SplitDir::Right, 0.1));
        assert!(tree.split(2, 3, SplitDir::Down, 0.3));
        assert!(tree.split(1, 4, SplitDir::Down, 0.2));
        assert_eq!(tree.ratios(), [0.1, 0.2, 0.3]);
        for index in 0..4 {
            tree.set_ratio(index, 0.5 + index as f32 / 10.);
        }
        assert_eq!(tree.ratios(), [0.5, 0.6, 0.7]);
    }

    #[test]
    fn trees_survive_encoding_and_bad_ones_are_rejected() {
        let decode = |bytes: &[u8]| postcard::from_bytes::<SplitTree>(bytes);
        let mut tree = SplitTree::Pane(0);
        let depth = MAX_DEPTH as u64;
        for pane in 0..depth {
            assert!(tree.split(pane, pane + 1, SplitDir::Right, 0.25));
        }
        assert!(!tree.split(depth, depth + 1, SplitDir::Right, 0.25));
        let bytes = postcard::to_stdvec(&tree).unwrap();
        assert_eq!(decode(&bytes).unwrap(), tree);

        let split = || Node::Split {
            dir: SplitDir::Down,
            ratio: 0.5,
        };
        let mut deep: Vec<_> = (0..100_000).map(|_| split()).collect();
        deep.extend((0..100_001).map(Node::Pane));
        for nodes in [
            vec![],
            vec![split(), Node::Pane(1)],
            vec![Node::Pane(1), Node::Pane(2)],
            deep,
        ] {
            assert!(decode(&postcard::to_stdvec(&nodes).unwrap()).is_err());
        }
    }
}
