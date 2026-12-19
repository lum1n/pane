//! Windows never stay on a display that is gone.
//!
//! When a display is unplugged its workspaces stay in the model (so they can
//! go home on replug), but their windows are *folded* onto the displays that
//! are left:
//! - the workspace the gone display was showing joins the workspace its host
//!   display is showing, so what was on screen stays on screen, tiled;
//! - its other workspaces join the host's workspace of the same name, so
//!   `mod-2` still finds what was on the gone display's "2".
//!
//! Floating windows go along and keep their place relative to the display.
//! Each folded workspace remembers its tree and which windows left it. When
//! its display is back, the windows that are still where they were folded
//! to go home to their old tiles; a window the user moved since stays put.
//!
//! [`fold_guests`] runs from [`crate::reconcile::repair`], so no window can
//! be left in a guest workspace, whatever put it there (a display change, a
//! restart on fewer displays, undo, an app relaunch, a profile slot).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;
use crate::model::{Model, WindowMode};
use crate::tree::{AppSlot, InsertAt, Leaf, SerNode};
use crate::workspace::split_id;
use crate::{DisplayId, WindowId, WorkspaceId};

/// A workspace whose display went away, and the windows taken out of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folded {
    /// Its tree when its windows were first taken out.
    pub tree: SerNode,
    /// Windows taken out, by id.
    #[serde(default)]
    pub windows: BTreeMap<WindowId, Moved>,
}

/// Where a folded window went.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moved {
    /// The workspace it was moved to (kept up to date if that one folds too).
    pub host: WorkspaceId,
    /// The profile slot it filled at home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<AppSlot>,
}

/// Windows of `ws`: tiled ones in tree order, then floating ones.
fn live_windows(m: &Model, ws: &str) -> Vec<WindowId> {
    let Some(w) = m.ws(ws) else { return vec![] };
    let mut v: Vec<WindowId> = m
        .tree
        .windows(w.root)
        .into_iter()
        .filter(|x| m.windows.contains_key(x))
        .collect();
    v.extend(w.floating.iter().filter(|x| m.windows.contains_key(x)));
    v
}

/// Take a window out of its workspace's tree and floating list.
fn take_out(m: &mut Model, wid: WindowId, ws: &str) {
    let Some(w) = m.ws(ws) else { return };
    let root = w.root;
    if let Some(n) = m.tree.find_window(root, wid) {
        m.tree.remove(n);
    }
    let w = m.ws_mut(ws).unwrap();
    w.floating.retain(|f| *f != wid);
    if w.focused == Some(wid) {
        w.focused = None;
    }
    if w.fullscreen == Some(wid) {
        w.fullscreen = None;
    }
}

/// `r`, which was on a display with frame `from`, at the same offset on
/// display `to`, kept inside `to_visible`.
fn carry(r: Rect, from: Option<Rect>, to: Rect, to_visible: Rect) -> Rect {
    let moved = match from {
        Some(f) => Rect::new(to.x + (r.x - f.x), to.y + (r.y - f.y), r.w, r.h),
        None => r,
    };
    moved.fit_into(&to_visible)
}

/// Frame of a display: connected, else as last seen.
fn display_frame(m: &Model, d: &str) -> Option<Rect> {
    m.display(d)
        .map(|x| x.frame)
        .or_else(|| m.display_frames.get(d).copied())
}

/// Move a floating window's frame from display `from` to display `to`.
fn carry_float(m: &mut Model, wid: WindowId, from: &str, to: &str) {
    let Some(target) = m.display(to).cloned() else {
        return;
    };
    let src = display_frame(m, from);
    let Some(w) = m.windows.get_mut(&wid) else {
        return;
    };
    let r = w.float_frame.unwrap_or(w.actual);
    w.float_frame = Some(carry(r, src, target.frame, target.visible_frame));
}

/// Is `ws` a guest: its home display is not connected?
fn is_orphaned(m: &Model, ws: &str) -> bool {
    !m.displays.is_empty() && m.ws(ws).is_some_and(|w| m.display(&w.home).is_none())
}

/// Where the windows of guest workspace `g` go.
fn target_for(m: &mut Model, g: &WorkspaceId) -> (WorkspaceId, DisplayId) {
    let w = m.ws(g).unwrap();
    let (home, name, on) = (w.home.clone(), w.name.clone(), w.display.clone());
    let host = if m.display(&on).is_some() {
        on
    } else {
        m.main_display_id().unwrap_or_default()
    };
    let was_shown = m.remembered_visible.get(&home) == Some(g) || m.visible.get(&host) == Some(g);
    if was_shown {
        if let Some(v) = m
            .visible
            .get(&host)
            .filter(|v| m.ws(v).is_some_and(|x| x.home == host))
        {
            return (v.clone(), host);
        }
    }
    (m.ensure_workspace(&host, &name), host)
}

/// Move every window out of workspaces whose display is gone. Returns
/// whether anything moved.
pub fn fold_guests(m: &mut Model) -> bool {
    if m.displays.is_empty() {
        return false;
    }
    let guests: Vec<WorkspaceId> = m
        .workspaces
        .iter()
        .map(|w| w.id.clone())
        .filter(|id| is_orphaned(m, id) && !live_windows(m, id).is_empty())
        .collect();
    let mut moved_any = false;
    for g in guests {
        let (target, host) = target_for(m, &g);
        if target == g {
            continue;
        }
        let home = m.ws(&g).unwrap().home.clone();
        let wids = live_windows(m, &g);
        tracing::info!(from = %g, to = %target, windows = wids.len(), "display gone: moving its windows");
        if !m.folded.contains_key(&g) {
            let root = m.ws(&g).unwrap().root;
            m.folded.insert(
                g.clone(),
                Folded {
                    tree: m.tree.to_ser(root),
                    windows: BTreeMap::new(),
                },
            );
        }
        let focused = m.ws(&g).unwrap().focused;
        for wid in wids {
            take_out(m, wid, &g);
            let floating = m.windows[&wid].mode == WindowMode::Floating;
            // The active profile's workspaces hold its apps only.
            let bundle = m.windows[&wid].bundle_id.clone();
            let dest = if floating {
                target.clone()
            } else {
                crate::overflow::redirect(m, &bundle, Some(wid), &target)
                    .unwrap_or_else(|| target.clone())
            };
            // A window folded here from elsewhere keeps its first home.
            let earlier = m
                .folded
                .iter_mut()
                .filter(|(k, _)| **k != g)
                .find_map(|(_, f)| f.windows.get_mut(&wid).filter(|x| x.host == g));
            match earlier {
                Some(rec) => rec.host = dest.clone(),
                None => {
                    let slot = m.windows.get_mut(&wid).unwrap().slot.take();
                    m.folded.get_mut(&g).unwrap().windows.insert(
                        wid,
                        Moved {
                            host: dest.clone(),
                            slot,
                        },
                    );
                }
            }
            if floating {
                carry_float(m, wid, &home, &host);
                m.ws_mut(&dest).unwrap().floating.push(wid);
            } else {
                let at = if dest == target {
                    InsertAt::End
                } else {
                    crate::overflow::insert_at(m, &dest, &bundle)
                };
                let root = m.ws(&dest).unwrap().root;
                m.tree.insert_leaf(root, Leaf::Window(wid), at);
            }
            m.windows.get_mut(&wid).unwrap().workspace = dest.clone();
            m.last_sent.remove(&wid);
            moved_any = true;
        }
        // Only if it went there: a window sent on to another workspace
        // (the profile's overflow) must not be focused from this one.
        if let Some(f) = focused.filter(|f| m.windows.get(f).is_some_and(|w| w.workspace == target))
        {
            let t = m.ws_mut(&target).unwrap();
            if t.focused.is_none() {
                t.focused = Some(f);
            }
        }
        // A guest that was being shown hands the display to where its
        // windows went.
        if m.visible.get(&host) == Some(&g) {
            m.visible.insert(host.clone(), target.clone());
            m.remembered_visible.insert(host.clone(), target.clone());
        }
        if m.folded.get(&g).is_some_and(|f| f.windows.is_empty()) {
            m.folded.remove(&g);
        }
    }
    if moved_any {
        m.layout_dirty = true;
    }
    moved_any
}

/// Send folded windows home to workspaces whose display is back. Returns
/// whether anything moved.
pub fn return_home(m: &mut Model) -> bool {
    if m.displays.is_empty() || m.folded.is_empty() {
        return false;
    }
    let ready: Vec<WorkspaceId> = m
        .folded
        .keys()
        .filter(|id| {
            let home = m
                .ws(id)
                .map(|w| w.home.clone())
                .unwrap_or_else(|| split_id(id).0.to_string());
            m.display(&home).is_some()
        })
        .cloned()
        .collect();
    let mut moved_any = false;
    for x in ready {
        let f = m.folded.remove(&x).unwrap();
        let ws_id = match m.ws(&x) {
            Some(_) => x.clone(),
            None => {
                let (home, name) = split_id(&x);
                let (home, name) = (home.to_string(), name.to_string());
                m.ensure_workspace(&home, &name)
            }
        };
        let home = m.ws(&ws_id).unwrap().home.clone();
        // Still where they were folded to: live windows, and ghosts of
        // windows whose app quit (or that Pane has not rediscovered yet).
        let mut returning: Vec<(WindowId, &Moved)> = Vec::new();
        for (wid, rec) in &f.windows {
            let back = match m.windows.get(wid) {
                Some(w) => w.workspace == rec.host,
                None => {
                    m.ghosts.contains_key(wid)
                        && m.ws(&rec.host)
                            .is_some_and(|h| m.tree.find_window(h.root, *wid).is_some())
                }
            };
            if back {
                returning.push((*wid, rec));
            }
        }
        let back: BTreeSet<WindowId> = returning.iter().map(|r| r.0).collect();
        for (wid, rec) in &returning {
            take_out(m, *wid, &rec.host);
        }
        let root = m.ws(&ws_id).unwrap().root;
        let live_here: BTreeSet<WindowId> = live_windows(m, &ws_id).into_iter().collect();
        if live_here.is_empty() {
            m.tree.fill_from_ser(root, &f.tree);
        }
        let floating_back = |m: &Model, w: &WindowId| {
            m.windows
                .get(w)
                .is_some_and(|i| i.mode == WindowMode::Floating)
        };
        for n in m.tree.leaves(root) {
            let Some(Leaf::Window(w)) = m.tree.leaf(n).cloned() else {
                continue;
            };
            let keep = (back.contains(&w) && !floating_back(m, &w))
                || live_here.contains(&w)
                || (!m.windows.contains_key(&w)
                    && m.ghosts.contains_key(&w)
                    && !f.windows.contains_key(&w));
            if keep {
                continue;
            }
            match f.windows.get(&w).and_then(|r| r.slot.clone()) {
                // The slot it filled waits for its app again.
                Some(s) if !back.contains(&w) => *m.tree.leaf_mut(n).unwrap() = Leaf::Slot(s),
                _ => {
                    m.tree.remove(n);
                }
            }
        }
        for (wid, rec) in &returning {
            let Some(info) = m.windows.get(wid) else {
                // A ghost: its leaf is back in place, if the tree had one.
                if m.tree.find_window(root, *wid).is_none() {
                    m.tree.insert_leaf(root, Leaf::Window(*wid), InsertAt::End);
                }
                continue;
            };
            let host_display = m
                .ws(&rec.host)
                .map(|h| h.display.clone())
                .unwrap_or_default();
            if info.mode == WindowMode::Floating {
                carry_float(m, *wid, &host_display, &home);
                m.ws_mut(&ws_id).unwrap().floating.push(*wid);
            } else if m.tree.find_window(root, *wid).is_none() {
                // Not in the old tree (it arrived later): its slot if the tree
                // still has one, else at the end.
                let slot_leaf = rec.slot.as_ref().and_then(|s| {
                    m.tree
                        .find_leaf(root, |l| matches!(l, Leaf::Slot(x) if x == s))
                });
                match slot_leaf {
                    Some(n) => *m.tree.leaf_mut(n).unwrap() = Leaf::Window(*wid),
                    None => {
                        m.tree.insert_leaf(root, Leaf::Window(*wid), InsertAt::End);
                    }
                }
            }
            let w = m.windows.get_mut(wid).unwrap();
            w.workspace = ws_id.clone();
            if rec.slot.is_some() {
                w.slot = rec.slot.clone();
            }
            m.last_sent.remove(wid);
        }
        tracing::info!(to = %ws_id, windows = returning.len(), "display back: windows going home");
        moved_any |= !returning.is_empty();
        m.layout_dirty = true;
    }
    moved_any
}

/// A workspace id changed (`rename_ws`): follow it in the fold records.
pub fn rename(m: &mut Model, from: &str, to: &WorkspaceId) {
    if let Some(f) = m.folded.remove(from) {
        m.folded.insert(to.clone(), f);
    }
    for f in m.folded.values_mut() {
        for r in f.windows.values_mut() {
            if r.host == from {
                r.host = to.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carry_keeps_the_offset_and_stays_inside() {
        let from = Rect::new(1920.0, 0.0, 2560.0, 1440.0);
        let to = Rect::new(0.0, 0.0, 1512.0, 982.0);
        let vis = Rect::new(0.0, 30.0, 1512.0, 952.0);
        let r = carry(Rect::new(2020.0, 100.0, 400.0, 300.0), Some(from), to, vis);
        assert_eq!(r, Rect::new(100.0, 100.0, 400.0, 300.0));
        let big = carry(
            Rect::new(3920.0, 900.0, 2000.0, 1000.0),
            Some(from),
            to,
            vis,
        );
        assert!(big.x >= vis.x && big.max_x() <= vis.max_x());
        assert!(big.y >= vis.y && big.max_y() <= vis.max_y());
    }
}
