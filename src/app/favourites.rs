// SPDX-License-Identifier: GPL-3.0-only

//! Favourite folders and labels, of every account, at the top of the
//! sidebar: adding, removing and putting them in order.

use super::*;

/// How far the pointer moves before a press is a drag and not a click.
const THRESHOLD: f32 = 6.0;

#[derive(Debug, Clone)]
pub enum FavouriteMsg {
    /// Adds a folder at the end, or takes it out.
    Set(FolderId, bool),
    /// Folds the section away or open.
    Fold,
    /// The button went down on a favourite: it may be dragged. With how
    /// far apart the rows are.
    Press(FolderId, f32),
    /// The pointer's height in the window.
    DragMove(f32),
    DragEnd,
}

/// A favourite being dragged to another place.
#[derive(Debug)]
pub struct FavouriteDrag {
    folder: FolderId,
    /// The favourites as they were.
    before: Vec<FolderId>,
    /// And as shown, with the dragged one where it would be dropped.
    order: Vec<FolderId>,
    /// How far apart the rows are.
    pitch: f32,
    /// Where the pointer was first seen.
    origin: Option<f32>,
    /// Moved further than a click.
    moved: bool,
}

impl FavouriteDrag {
    /// Follows the pointer to this height.
    fn follow(&mut self, y: f32) {
        let dy = y - *self.origin.get_or_insert(y);
        self.moved |= dy.abs() > THRESHOLD;
        if self.moved {
            self.order = moved(&self.before, self.folder, (dy / self.pitch).round() as i64);
        }
    }
}

/// The folders with one of them moved down (or up, below zero) by so many
/// places, as far as the ends.
fn moved(folders: &[FolderId], folder: FolderId, by: i64) -> Vec<FolderId> {
    let mut order = folders.to_vec();
    if let Some(from) = order.iter().position(|f| *f == folder) {
        let to = (from as i64 + by).clamp(0, order.len() as i64 - 1) as usize;
        let folder = order.remove(from);
        order.insert(to, folder);
    }
    order
}

impl App {
    /// The favourites in the order shown.
    pub(super) fn favourites(&self) -> Vec<&Folder> {
        let mut favourites: Vec<&Folder> = self
            .folders
            .values()
            .flatten()
            .filter(|f| f.favourite.is_some())
            .collect();
        match &self.favourite_drag {
            Some(drag) => {
                favourites.sort_by_key(|f| drag.order.iter().position(|id| *id == f.id));
            }
            None => favourites.sort_by_key(|f| f.favourite),
        }
        favourites
    }

    /// The favourite being dragged, once it is more than a click.
    pub(super) fn dragged_favourite(&self) -> Option<FolderId> {
        self.favourite_drag
            .as_ref()
            .filter(|d| d.moved)
            .map(|d| d.folder)
    }

    pub(super) fn on_favourite(&mut self, msg: FavouriteMsg) {
        match msg {
            FavouriteMsg::Set(id, on) => {
                self.folder_menu = None;
                let mut ids: Vec<FolderId> = self.favourites().iter().map(|f| f.id).collect();
                ids.retain(|f| *f != id);
                if on {
                    ids.push(id);
                }
                self.save_favourites(&ids);
            }
            FavouriteMsg::Fold => {
                self.settings.favourites_folded = !self.settings.favourites_folded;
                self.settings.save();
            }
            FavouriteMsg::Press(folder, pitch) => {
                let before: Vec<FolderId> = self.favourites().iter().map(|f| f.id).collect();
                self.favourite_drag = Some(FavouriteDrag {
                    folder,
                    order: before.clone(),
                    before,
                    pitch,
                    origin: None,
                    moved: false,
                });
            }
            FavouriteMsg::DragMove(y) => {
                if let Some(drag) = &mut self.favourite_drag {
                    drag.follow(y);
                    if drag.moved {
                        // An open menu would stand between the rows.
                        self.folder_menu = None;
                    }
                }
            }
            FavouriteMsg::DragEnd => {
                if let Some(drag) = self.favourite_drag.take()
                    && drag.order != drag.before
                {
                    self.save_favourites(&drag.order);
                }
            }
        }
    }

    fn save_favourites(&mut self, ids: &[FolderId]) {
        let Ok(service) = &self.service else { return };
        if let Err(e) = service.set_favourites(ids) {
            tracing::warn!("could not save the favourites: {e}");
            self.notice = Some(e.to_string());
        }
        self.rebuild_nav();
    }
}

#[cfg(test)]
mod tests {
    use super::{FavouriteDrag, moved};

    #[test]
    fn a_favourite_moves_as_far_as_the_ends() {
        assert_eq!(moved(&[1, 2, 3, 4], 2, 1), [1, 3, 2, 4]);
        assert_eq!(moved(&[1, 2, 3, 4], 3, -2), [3, 1, 2, 4]);
        assert_eq!(moved(&[1, 2, 3, 4], 2, 9), [1, 3, 4, 2]);
        assert_eq!(moved(&[1, 2, 3, 4], 2, -9), [2, 1, 3, 4]);
        assert_eq!(moved(&[1, 2], 7, 1), [1, 2], "no longer a favourite");
        assert!(moved(&[], 7, 1).is_empty());
    }

    #[test]
    fn a_drag_follows_the_pointer_and_back() {
        let mut drag = FavouriteDrag {
            folder: 1,
            before: vec![1, 2, 3],
            order: vec![1, 2, 3],
            pitch: 30.0,
            origin: None,
            moved: false,
        };
        drag.follow(100.0);
        drag.follow(104.0);
        assert!(!drag.moved, "a click that shook");
        drag.follow(128.0);
        assert!(drag.moved);
        assert_eq!(drag.order, [2, 1, 3]);
        drag.follow(165.0);
        assert_eq!(drag.order, [2, 3, 1]);
        drag.follow(101.0);
        assert_eq!(drag.order, [1, 2, 3]);
    }
}
