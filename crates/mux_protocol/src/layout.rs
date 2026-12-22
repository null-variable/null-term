//! How the panes of a tab share its space.

use crate::PaneId;
use serde::{Deserialize, Serialize};

pub type TabId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub layout: SplitTree,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Where the second side goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

    /// Puts `new` beside `pane`. Returns false when `pane` is not in this tree.
    pub fn split(&mut self, pane: PaneId, new: PaneId, dir: SplitDir, ratio: f32) -> bool {
        match self {
            Self::Pane(id) if *id == pane => {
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
                first.split(pane, new, dir, ratio) || second.split(pane, new, dir, ratio)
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
}
