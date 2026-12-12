//! The active profile owns its workspaces.
//!
//! Applying a profile records which workspaces it lays out and which apps
//! its slots name ([`ProfileScope`]). From then on a tiled window that fills
//! no slot is kept out of those workspaces:
//! - a window of an app the profile names joins that app's workspace, next
//!   to the app's other window, so an app's windows stay together;
//! - a window of any other app goes to the display's overflow workspace:
//!   the first number after the profile's workspaces there (a profile on
//!   "1" and "2" sends the rest to "3").
//!
//! This is checked where Pane chooses a workspace for a window: when the
//! profile is applied, when a window appears, and when a display goes away
//! (see [`crate::fold`]). Moving a window by hand is the user's choice and
//! is left alone.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::model::Model;
use crate::tree::{InsertAt, Leaf, NodeId};
use crate::{WindowId, WorkspaceId};

/// What the active profile lays out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileScope {
    /// Workspaces the profile fills.
    pub workspaces: BTreeSet<WorkspaceId>,
    /// Bundle ids its slots name.
    pub apps: BTreeSet<String>,
}

/// Does the tree of `ws` hold `bundle` (a slot for it, or one of its
/// windows other than `except`)?
fn holds_app(m: &Model, ws: &str, bundle: &str, except: Option<WindowId>) -> bool {
    let Some(w) = m.ws(ws) else { return false };
    m.tree
        .find_leaf(w.root, |l| match l {
            Leaf::Slot(s) => s.bundle_id == bundle,
            Leaf::Window(x) => {
                Some(*x) != except && m.windows.get(x).is_some_and(|i| i.bundle_id == bundle)
            }
        })
        .is_some()
}

/// Is `ws` on a connected display it belongs to (not a guest)?
fn at_home(m: &Model, ws: &str) -> bool {
    m.ws(ws)
        .is_some_and(|w| w.display == w.home && m.display(&w.home).is_some())
}

/// The overflow workspace of display `d`: the first number after the
/// profile's own workspaces there.
pub fn overflow_ws(m: &mut Model, d: &str) -> WorkspaceId {
    let Some(scope) = &m.profile_scope else {
        return m.ensure_workspace(d, "1");
    };
    let names: BTreeSet<String> = scope
        .workspaces
        .iter()
        .filter_map(|id| m.ws(id))
        .filter(|w| w.home == d)
        .map(|w| w.name.clone())
        .collect();
    let mut n = names
        .iter()
        .filter_map(|x| x.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    while names.contains(&n.to_string()) {
        n += 1;
    }
    m.ensure_workspace(d, &n.to_string())
}

/// Where a tiled window of `bundle` that fills no slot should go instead of
/// workspace `ws`, or `None` when `ws` is fine.
pub fn redirect(
    m: &mut Model,
    bundle: &str,
    wid: Option<WindowId>,
    ws: &str,
) -> Option<WorkspaceId> {
    let scope = m.profile_scope.as_ref()?;
    if !scope.workspaces.contains(ws) {
        return None;
    }
    let display = m.ws(ws)?.display.clone();
    if scope.apps.contains(bundle) {
        if holds_app(m, ws, bundle, wid) {
            return None;
        }
        // The app's own workspace: on this display first, a shown one first.
        let mut cands: Vec<&WorkspaceId> = scope
            .workspaces
            .iter()
            .filter(|id| at_home(m, id) && holds_app(m, id, bundle, wid))
            .collect();
        cands.sort_by_key(|id| {
            (
                m.ws(id).is_none_or(|w| w.display != display),
                !m.is_visible(id),
            )
        });
        if let Some(t) = cands.first() {
            return Some((*t).clone());
        }
    }
    Some(overflow_ws(m, &display))
}

/// Where to put a window of `bundle` in `ws`: after the app's last window
/// there, else at the end.
pub fn insert_at(m: &Model, ws: &str, bundle: &str) -> InsertAt {
    let Some(w) = m.ws(ws) else {
        return InsertAt::End;
    };
    let sibling: Option<NodeId> = m.tree.leaves(w.root).into_iter().rev().find(|n| {
        matches!(m.tree.leaf(*n), Some(Leaf::Window(x))
            if m.windows.get(x).is_some_and(|i| i.bundle_id == bundle))
    });
    sibling.map(InsertAt::After).unwrap_or(InsertAt::End)
}

/// An unfilled slot for `bundle` in `ws`, if there is one.
pub fn idle_slot(m: &Model, ws: &str, bundle: &str) -> Option<NodeId> {
    let w = m.ws(ws)?;
    m.tree.find_leaf(
        w.root,
        |l| matches!(l, Leaf::Slot(s) if s.bundle_id == bundle),
    )
}

/// A workspace id changed: follow it.
pub fn rename(m: &mut Model, from: &str, to: &WorkspaceId) {
    if let Some(s) = &mut m.profile_scope {
        if s.workspaces.remove(from) {
            s.workspaces.insert(to.clone());
        }
    }
}
