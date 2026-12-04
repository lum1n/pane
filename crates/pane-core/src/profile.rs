//! Profiles: a saved desk ("which app in which pane on which screen").
//!
//! Profiles are trees of [`AppSlot`] leaves per display. Editor operations
//! run on the same [`Tree`] code as live layouts.

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::display::{Display, DisplayRef};
use crate::geometry::{Direction, Orientation};
use crate::tree::{AppSlot, InsertAt, Leaf, NodeId, SerNode, Tree};
use crate::DisplayId;

pub const PROFILE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default = "version_one")]
    pub version: u32,
    /// When to apply this profile by itself (`[when]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<ProfileCondition>,
    #[serde(default, rename = "display")]
    pub displays: Vec<ProfileDisplay>,
}

/// The desk a profile is for: it applies by itself when the connected
/// displays come to match.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileCondition {
    /// Displays that must all be connected: `uuid:...`, `name:...` or a
    /// `[[display]]` alias. Positions (`left`, `main`) match any display.
    pub displays: Vec<String>,
    /// No other display may be connected (the default). With `false`, more
    /// displays are fine and the profile with the most matching ones wins.
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub exact: bool,
}

fn yes() -> bool {
    true
}

impl ProfileCondition {
    /// A condition matching exactly these displays, by UUID.
    pub fn for_displays(displays: &[Display]) -> ProfileCondition {
        let mut ids: Vec<String> = displays.iter().map(|d| format!("uuid:{}", d.id)).collect();
        ids.sort();
        ProfileCondition {
            displays: ids,
            exact: true,
        }
    }

    /// How well the connected (ranked) displays match: `None` if they don't,
    /// else a score where higher is more specific.
    pub fn score(&self, displays: &[Display], config: &Config) -> Option<usize> {
        if self.displays.is_empty() {
            return None;
        }
        let mut used: Vec<&str> = Vec::new();
        for r in &self.displays {
            let d = config.display_ref(r).resolve(displays)?;
            if used.contains(&d.id.as_str()) {
                return None;
            }
            used.push(&d.id);
        }
        if self.exact && used.len() != displays.len() {
            return None;
        }
        // An exact match beats any partial one; then more displays wins.
        Some(used.len() + if self.exact { 1000 } else { 0 })
    }
}

/// Key identifying a set of connected displays (order does not matter).
pub fn topology_key(displays: &[Display]) -> String {
    let mut ids: Vec<&str> = displays.iter().map(|d| d.id.as_str()).collect();
    ids.sort_unstable();
    ids.join(",")
}

/// The profile meant for the connected displays: the best-scoring `[when]`
/// match. The active profile wins a tie, then the first name alphabetically.
pub fn pick_for_displays<'a>(
    profiles: &'a [Profile],
    displays: &[Display],
    config: &Config,
    active: Option<&str>,
) -> Option<&'a Profile> {
    profiles
        .iter()
        .filter_map(|p| Some((p.when.as_ref()?.score(displays, config)?, p)))
        .max_by(|(sa, a), (sb, b)| {
            sa.cmp(sb)
                .then_with(|| (active == Some(&a.name)).cmp(&(active == Some(&b.name))))
                .then_with(|| b.name.cmp(&a.name))
        })
        .map(|(_, p)| p)
}

fn version_one() -> u32 {
    PROFILE_VERSION
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileDisplay {
    /// Display reference in short form (`left`, `main`, `uuid:...`, a config alias).
    pub display: String,
    /// UUID of the display this entry was captured on. Tried before
    /// `display`, so a position like `right` cannot swap with another
    /// screen when the arrangement is ambiguous (stacked monitors); `display`
    /// is the fallback when that screen is not connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    /// Workspace name on that display ("1", "2", "web").
    pub workspace: String,
    pub tree: SerNode,
    /// Shown on its display after applying. Without any, a display shows
    /// its first workspace in the profile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub visible: bool,
}

impl ProfileDisplay {
    /// The connected display this entry is for: the one with its `uuid`
    /// if connected, else what its `display` reference resolves to.
    pub fn resolve<'a>(&self, displays: &'a [Display], config: &Config) -> Option<&'a Display> {
        self.uuid
            .as_deref()
            .and_then(|u| DisplayRef::Uuid(u.to_string()).resolve(displays))
            .or_else(|| config.display_ref(&self.display).resolve(displays))
    }
}

impl Profile {
    /// Pin entries that go by position to the screen they resolve to now.
    /// Nothing is pinned on a desk the `[when]` does not match, nor where
    /// different references land on one screen: positions mean something
    /// else there than on the profile's own desk.
    pub fn pin_positions(&mut self, displays: &[Display], config: &Config) {
        if self
            .when
            .as_ref()
            .is_some_and(|w| w.score(displays, config).is_none())
        {
            return;
        }
        let targets: Vec<(DisplayRef, Option<DisplayId>)> = self
            .displays
            .iter()
            .map(|pd| {
                let id = pd.resolve(displays, config).map(|d| d.id.clone());
                (config.display_ref(&pd.display), id)
            })
            .collect();
        for (pd, (r, id)) in self.displays.iter_mut().zip(&targets) {
            let shared = || targets.iter().any(|(r2, id2)| id2 == id && r2 != r);
            if pd.uuid.is_none() && matches!(r, DisplayRef::Position(_)) && !shared() {
                pd.uuid = id.clone();
            }
        }
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn from_toml(s: &str) -> Result<Profile, String> {
        let p: Profile = toml::from_str(s).map_err(|e| e.to_string())?;
        if p.version != PROFILE_VERSION {
            return Err(format!("profile version {} is not supported", p.version));
        }
        Ok(p)
    }

    /// File-name-safe form of the name.
    pub fn file_stem(name: &str) -> String {
        let s: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let s = s.trim().to_string();
        if s.is_empty() {
            "profile".into()
        } else {
            s
        }
    }

    /// Every slot with (display index, path).
    pub fn slots(&self) -> Vec<(usize, Vec<usize>, AppSlot)> {
        let mut out = Vec::new();
        for (i, d) in self.displays.iter().enumerate() {
            d.tree.for_each_leaf(&mut |path, leaf| {
                if let SerNode::Slot {
                    bundle_id,
                    title,
                    launch_args,
                } = leaf
                {
                    out.push((
                        i,
                        path.to_vec(),
                        AppSlot {
                            bundle_id: bundle_id.clone(),
                            title: title.clone(),
                            launch_args: launch_args.clone(),
                        },
                    ));
                }
            });
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DropZone {
    Center,
    Left,
    Right,
    Up,
    Down,
}

impl DropZone {
    fn dir(self) -> Option<Direction> {
        match self {
            DropZone::Center => None,
            DropZone::Left => Some(Direction::Left),
            DropZone::Right => Some(Direction::Right),
            DropZone::Up => Some(Direction::Up),
            DropZone::Down => Some(Direction::Down),
        }
    }
}

/// A tile address: display index plus index path (empty = the root).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileRef {
    pub display: usize,
    #[serde(default)]
    pub path: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProfileEdit {
    /// Drop an app from the palette onto a tile (or an empty display).
    Drop {
        at: TileRef,
        zone: DropZone,
        slot: AppSlot,
    },
    /// Drag an existing tile somewhere else.
    MoveTile {
        from: TileRef,
        to: TileRef,
        zone: DropZone,
    },
    Swap {
        a: TileRef,
        b: TileRef,
    },
    Remove {
        at: TileRef,
    },
    SetWeight {
        at: TileRef,
        weight: f64,
    },
    SetOrientation {
        at: TileRef,
        orientation: Orientation,
    },
    ToggleLayout {
        at: TileRef,
    },
    SetSlot {
        at: TileRef,
        slot: AppSlot,
    },
    SetWorkspace {
        display: usize,
        workspace: String,
    },
    SetDisplay {
        display: usize,
        display_ref: String,
    },
    AddDisplay {
        display_ref: String,
        workspace: String,
    },
    /// Make entry `display` the one its display shows (others for the same
    /// display stop being visible).
    SetVisible {
        display: usize,
    },
    RemoveDisplay {
        display: usize,
    },
    Rename {
        name: String,
    },
}

struct Work {
    tree: Tree,
    roots: Vec<NodeId>,
}

impl Work {
    fn new(p: &Profile) -> Work {
        let mut tree = Tree::new();
        let roots = p
            .displays
            .iter()
            .map(|d| tree.root_from_ser(&d.tree))
            .collect();
        Work { tree, roots }
    }

    fn node(&self, at: &TileRef) -> Result<NodeId, String> {
        let root = *self
            .roots
            .get(at.display)
            .ok_or("no such display in profile")?;
        self.tree
            .node_at_path(root, &at.path)
            .ok_or_else(|| "no such tile".to_string())
    }

    fn drop_leaf(&mut self, target: NodeId, zone: DropZone, leaf: Leaf) {
        let root = self.tree.root_of(target);
        match zone.dir() {
            None => {
                if self.tree.leaf(target).is_some() {
                    *self.tree.leaf_mut(target).unwrap() = leaf;
                } else {
                    let n = self.tree.children(target).len();
                    self.tree.insert_leaf(
                        root,
                        leaf,
                        if n == 0 {
                            InsertAt::End
                        } else {
                            InsertAt::After(*self.tree.children(target).last().unwrap())
                        },
                    );
                }
            }
            Some(dir) => {
                self.tree
                    .insert_leaf(root, leaf, InsertAt::Split { target, dir });
            }
        }
    }

    fn write_back(&self, p: &mut Profile) {
        for (i, r) in self.roots.iter().enumerate() {
            p.displays[i].tree = self.tree.to_ser(*r);
        }
    }
}

/// Apply an editor operation, returning the new profile.
pub fn edit(profile: &Profile, op: &ProfileEdit) -> Result<Profile, String> {
    let mut p = profile.clone();
    match op {
        ProfileEdit::SetWorkspace { display, workspace } => {
            if !crate::workspace::valid_name(workspace) {
                return Err(format!("`{workspace}` is not a valid workspace name"));
            }
            p.displays
                .get_mut(*display)
                .ok_or("no such display")?
                .workspace = workspace.trim().to_string();
            return Ok(p);
        }
        ProfileEdit::SetDisplay {
            display,
            display_ref,
        } => {
            let d = p.displays.get_mut(*display).ok_or("no such display")?;
            if d.display != *display_ref {
                d.display = display_ref.clone();
                // The pinned screen was for the old reference.
                d.uuid = None;
            }
            return Ok(p);
        }
        ProfileEdit::AddDisplay {
            display_ref,
            workspace,
        } => {
            if !crate::workspace::valid_name(workspace) {
                return Err(format!("`{workspace}` is not a valid workspace name"));
            }
            if p.displays
                .iter()
                .any(|d| d.display == *display_ref && d.workspace == *workspace)
            {
                return Err(format!(
                    "workspace {workspace} is already in this profile for that display"
                ));
            }
            // Another workspace on the same display: pinned to the same screen.
            let uuid = p
                .displays
                .iter()
                .find(|d| d.display == *display_ref)
                .and_then(|d| d.uuid.clone());
            p.displays.push(ProfileDisplay {
                display: display_ref.clone(),
                uuid,
                workspace: workspace.clone(),
                tree: SerNode::empty(),
                visible: false,
            });
            return Ok(p);
        }
        ProfileEdit::SetVisible { display } => {
            let r = p
                .displays
                .get(*display)
                .ok_or("no such display")?
                .display
                .clone();
            for (i, d) in p.displays.iter_mut().enumerate() {
                if d.display == r {
                    d.visible = i == *display;
                }
            }
            return Ok(p);
        }
        ProfileEdit::RemoveDisplay { display } => {
            if *display >= p.displays.len() {
                return Err("no such display".into());
            }
            p.displays.remove(*display);
            return Ok(p);
        }
        ProfileEdit::Rename { name } => {
            p.name = name.clone();
            return Ok(p);
        }
        _ => {}
    }
    let mut w = Work::new(&p);
    match op {
        ProfileEdit::Drop { at, zone, slot } => {
            let t = w.node(at)?;
            w.drop_leaf(t, *zone, Leaf::Slot(slot.clone()));
        }
        ProfileEdit::MoveTile { from, to, zone } => {
            let src = w.node(from)?;
            let dst = w.node(to)?;
            if src == dst {
                return Ok(p);
            }
            let leaf = w.tree.leaf(src).cloned().ok_or("can only move tiles")?;
            let dst_root = w.roots[to.display];
            w.tree.remove(src);
            let dst = if w.tree.contains(dst) { dst } else { dst_root };
            w.drop_leaf(dst, *zone, leaf);
        }
        ProfileEdit::Swap { a, b } => {
            let (na, nb) = (w.node(a)?, w.node(b)?);
            w.tree.swap_leaves(na, nb);
        }
        ProfileEdit::Remove { at } => {
            let n = w.node(at)?;
            if w.roots.contains(&n) {
                w.tree.clear(n);
            } else {
                w.tree.remove(n);
            }
        }
        ProfileEdit::SetWeight { at, weight } => {
            let n = w.node(at)?;
            w.tree.set_weight(n, *weight);
        }
        ProfileEdit::SetOrientation { at, orientation } => {
            let n = w.node(at)?;
            let c = w.tree.owning_container(n).ok_or("no container")?;
            w.tree.container_mut(c).unwrap().orientation = *orientation;
        }
        ProfileEdit::ToggleLayout { at } => {
            let n = w.node(at)?;
            w.tree.toggle_layout(n);
        }
        ProfileEdit::SetSlot { at, slot } => {
            if let Some(t) = &slot.title {
                regex::Regex::new(t).map_err(|e| format!("bad title regex: {e}"))?;
            }
            let n = w.node(at)?;
            *w.tree.leaf_mut(n).ok_or("not a tile")? = Leaf::Slot(slot.clone());
        }
        _ => unreachable!(),
    }
    w.write_back(&mut p);
    Ok(p)
}

/// Does a window title satisfy a slot's title regex?
pub fn title_matches(slot: &AppSlot, title: &str) -> bool {
    match &slot.title {
        None => true,
        Some(re) => regex::Regex::new(re)
            .map(|r| r.is_match(title))
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(b: &str) -> AppSlot {
        AppSlot {
            bundle_id: b.into(),
            title: None,
            launch_args: vec![],
        }
    }

    fn base() -> Profile {
        Profile {
            name: "work".into(),
            version: 1,
            when: None,
            displays: vec![ProfileDisplay {
                display: "left".into(),
                uuid: None,
                workspace: "1".into(),
                tree: SerNode::empty(),
                visible: false,
            }],
        }
    }

    #[test]
    fn entry_resolves_its_uuid_before_its_reference() {
        use crate::display::testutil::{subset, three};
        let cfg = Config::default();
        // Captured as `right` on R, but the ranks have since swapped (a
        // stacked arrangement read differently): R is now in the middle.
        let mut ds = three();
        ds[1].position_rank = 2;
        ds[2].position_rank = 1;
        let mut pd = base().displays.remove(0);
        pd.display = "right".into();
        assert_eq!(pd.resolve(&ds, &cfg).unwrap().id, "C");
        pd.uuid = Some("r".into());
        assert_eq!(pd.resolve(&ds, &cfg).unwrap().id, "R");
        // Its screen is gone: the reference decides.
        assert_eq!(pd.resolve(&subset(&["L", "C"]), &cfg).unwrap().id, "C");
    }

    #[test]
    fn pin_positions_only_on_the_profiles_own_desk() {
        use crate::display::testutil::{subset, three};
        let cfg = Config::default();
        let ds = three();
        let entry = |r: &str| ProfileDisplay {
            display: r.into(),
            ..base().displays.remove(0)
        };
        let uuids = |p: &Profile| -> Vec<Option<String>> {
            p.displays.iter().map(|d| d.uuid.clone()).collect()
        };
        let mut p = base();
        p.displays = ["center", "right", "main", "uuid:L"].map(entry).to_vec();
        // `main` shares C with `center`: ambiguous, so neither is pinned.
        let mut q = p.clone();
        q.pin_positions(&ds, &cfg);
        assert_eq!(uuids(&q), vec![None, Some("R".into()), None, None]);

        p.displays.remove(2);
        p.when = Some(ProfileCondition::for_displays(&ds));
        let mut q = p.clone();
        q.pin_positions(&subset(&["L", "C"]), &cfg);
        assert_eq!(q, p, "not its desk");
        q.pin_positions(&ds, &cfg);
        assert_eq!(uuids(&q), vec![Some("C".into()), Some("R".into()), None]);

        // Stacked monitors trade ranks: the entries stay, and so do the pins.
        let mut swapped = ds.clone();
        swapped[1].position_rank = 2;
        swapped[2].position_rank = 1;
        assert_eq!(q.displays[0].resolve(&swapped, &cfg).unwrap().id, "C");
        assert_eq!(q.displays[1].resolve(&swapped, &cfg).unwrap().id, "R");
        let before = q.clone();
        q.pin_positions(&swapped, &cfg);
        assert_eq!(q, before);
    }

    #[test]
    fn pin_positions_pins_every_workspace_of_one_reference() {
        use crate::display::testutil::three;
        let cfg = Config::default();
        let entry = |r: &str, ws: &str| ProfileDisplay {
            display: r.into(),
            workspace: ws.into(),
            ..base().displays.remove(0)
        };
        let mut p = base();
        // Two workspaces on `center` share C, but through the same
        // reference: that is not ambiguous, so both are pinned.
        p.displays = vec![entry("center", "1"), entry("center", "2")];
        p.pin_positions(&three(), &cfg);
        assert_eq!(p.displays[0].uuid.as_deref(), Some("C"));
        assert_eq!(p.displays[1].uuid.as_deref(), Some("C"));
    }

    #[test]
    fn pin_positions_keeps_existing_pins_and_skips_other_references() {
        use crate::display::testutil::three;
        let cfg = Config::default();
        let entry = |r: &str| ProfileDisplay {
            display: r.into(),
            ..base().displays.remove(0)
        };
        let mut p = base();
        p.displays = ["left", "main", "name:Display R"].map(entry).to_vec();
        // Pinned elsewhere by hand: the pin wins over where `left` is now.
        p.displays[0].uuid = Some("R".into());
        p.pin_positions(&three(), &cfg);
        assert_eq!(p.displays[0].uuid.as_deref(), Some("R"));
        // `main` and names are not positions; they don't swap on their own.
        assert_eq!(p.displays[1].uuid, None);
        assert_eq!(p.displays[2].uuid, None);
    }

    #[test]
    fn pin_positions_without_displays_changes_nothing() {
        let mut p = base();
        let before = p.clone();
        p.pin_positions(&[], &Config::default());
        assert_eq!(p, before);
    }

    #[test]
    fn changing_an_entrys_display_unpins_it() {
        let mut p = base();
        p.displays[0].uuid = Some("L".into());
        let same = edit(
            &p,
            &ProfileEdit::SetDisplay {
                display: 0,
                display_ref: "left".into(),
            },
        )
        .unwrap();
        assert_eq!(same.displays[0].uuid.as_deref(), Some("L"));
        let added = edit(
            &p,
            &ProfileEdit::AddDisplay {
                display_ref: "left".into(),
                workspace: "2".into(),
            },
        )
        .unwrap();
        assert_eq!(added.displays[1].uuid.as_deref(), Some("L"));
        let moved = edit(
            &p,
            &ProfileEdit::SetDisplay {
                display: 0,
                display_ref: "right".into(),
            },
        )
        .unwrap();
        assert_eq!(moved.displays[0].display, "right");
        assert_eq!(moved.displays[0].uuid, None);
    }

    #[test]
    fn uuid_round_trips_and_is_omitted_when_unset() {
        let mut p = base();
        assert!(!p.to_toml().unwrap().contains("uuid"));
        p.displays[0].uuid = Some("37D8832A".into());
        let t = p.to_toml().unwrap();
        assert!(t.contains("uuid = \"37D8832A\""));
        assert_eq!(Profile::from_toml(&t).unwrap(), p);
    }

    #[test]
    fn drop_zones_build_tree() {
        let root = TileRef {
            display: 0,
            path: vec![],
        };
        let p = edit(
            &base(),
            &ProfileEdit::Drop {
                at: root.clone(),
                zone: DropZone::Center,
                slot: slot("mail"),
            },
        )
        .unwrap();
        let p = edit(
            &p,
            &ProfileEdit::Drop {
                at: TileRef {
                    display: 0,
                    path: vec![0],
                },
                zone: DropZone::Right,
                slot: slot("safari"),
            },
        )
        .unwrap();
        let p = edit(
            &p,
            &ProfileEdit::Drop {
                at: TileRef {
                    display: 0,
                    path: vec![1],
                },
                zone: DropZone::Down,
                slot: slot("term"),
            },
        )
        .unwrap();
        let slots: Vec<(Vec<usize>, String)> = p
            .slots()
            .into_iter()
            .map(|(_, path, s)| (path, s.bundle_id))
            .collect();
        assert_eq!(
            slots,
            vec![
                (vec![0], "mail".into()),
                (vec![1, 0], "safari".into()),
                (vec![1, 1], "term".into())
            ]
        );
        // Replace via centre drop, then move a tile.
        let p = edit(
            &p,
            &ProfileEdit::Drop {
                at: TileRef {
                    display: 0,
                    path: vec![0],
                },
                zone: DropZone::Center,
                slot: slot("notes"),
            },
        )
        .unwrap();
        let p = edit(
            &p,
            &ProfileEdit::MoveTile {
                from: TileRef {
                    display: 0,
                    path: vec![1, 1],
                },
                to: TileRef {
                    display: 0,
                    path: vec![0],
                },
                zone: DropZone::Left,
            },
        )
        .unwrap();
        let order: Vec<String> = p.slots().into_iter().map(|s| s.2.bundle_id).collect();
        assert_eq!(order, vec!["term", "notes", "safari"]);
    }

    #[test]
    fn toml_roundtrip() {
        let root = TileRef {
            display: 0,
            path: vec![],
        };
        let p = edit(
            &base(),
            &ProfileEdit::Drop {
                at: root.clone(),
                zone: DropZone::Center,
                slot: slot("com.apple.mail"),
            },
        )
        .unwrap();
        let p = edit(
            &p,
            &ProfileEdit::Drop {
                at: TileRef {
                    display: 0,
                    path: vec![0],
                },
                zone: DropZone::Down,
                slot: AppSlot {
                    bundle_id: "com.apple.Safari".into(),
                    title: Some("^Docs".into()),
                    launch_args: vec![],
                },
            },
        )
        .unwrap();
        let text = p.to_toml().unwrap();
        let back = Profile::from_toml(&text).unwrap();
        assert_eq!(back, p, "{text}");
    }

    #[test]
    fn bad_regex_rejected() {
        let p = edit(
            &base(),
            &ProfileEdit::Drop {
                at: TileRef {
                    display: 0,
                    path: vec![],
                },
                zone: DropZone::Center,
                slot: slot("a"),
            },
        )
        .unwrap();
        let bad = AppSlot {
            bundle_id: "a".into(),
            title: Some("(".into()),
            launch_args: vec![],
        };
        assert!(edit(
            &p,
            &ProfileEdit::SetSlot {
                at: TileRef {
                    display: 0,
                    path: vec![0]
                },
                slot: bad
            }
        )
        .is_err());
    }

    fn display(id: &str, name: &str, x: f64, main: bool) -> Display {
        Display {
            id: id.into(),
            name: name.into(),
            frame: crate::geometry::Rect::new(x, 0.0, 1000.0, 800.0),
            visible_frame: crate::geometry::Rect::new(x, 0.0, 1000.0, 800.0),
            is_main: main,
            scale: 1.0,
            position_rank: 0,
        }
    }

    fn desk(ds: Vec<Display>) -> Vec<Display> {
        let mut ds = ds;
        crate::display::rank_displays(&mut ds);
        ds
    }

    fn with_when(name: &str, displays: &[&str], exact: bool) -> Profile {
        Profile {
            name: name.into(),
            when: Some(ProfileCondition {
                displays: displays.iter().map(|s| s.to_string()).collect(),
                exact,
            }),
            ..base()
        }
    }

    #[test]
    fn when_matches_displays() {
        let cfg = Config::parse(
            "[[display]]\nname = \"office-left\"\nuuid = \"AAAAAAAA-0000-0000-0000-000000000001\"\n",
        )
        .unwrap();
        let a = "AAAAAAAA-0000-0000-0000-000000000001";
        let b = "BBBBBBBB-0000-0000-0000-000000000002";
        let laptop = display("LAPTOP", "Built-in Retina Display", 0.0, true);
        let office = desk(vec![
            display(a, "Dell U2720Q", -1000.0, false),
            laptop.clone(),
            display(b, "Dell U2720Q", 1000.0, false),
        ]);
        let alone = desk(vec![laptop.clone()]);

        let train = with_when("train", &["name:built-in"], true);
        let work = with_when(
            "work",
            &["office-left", &format!("uuid:{b}"), "uuid:laptop"],
            true,
        );
        let any_dell = with_when("dell", &[&format!("uuid:{a}")], false);
        let all = vec![any_dell.clone(), train.clone(), work.clone(), base()];

        assert!(train.when.as_ref().unwrap().score(&alone, &cfg).is_some());
        assert!(
            train.when.as_ref().unwrap().score(&office, &cfg).is_none(),
            "exact: other displays connected"
        );
        assert!(work.when.as_ref().unwrap().score(&alone, &cfg).is_none());
        let pick = |ds: &[Display], active| {
            pick_for_displays(&all, ds, &cfg, active).map(|p| p.name.as_str())
        };
        assert_eq!(pick(&office, None), Some("work"), "exact beats partial");
        assert_eq!(pick(&alone, None), Some("train"));
        assert_eq!(pick(&desk(vec![laptop.clone()])[..0], None), None);
        // Only the partial match applies with one office monitor unplugged.
        let half = desk(vec![display(a, "Dell", -1000.0, false), laptop.clone()]);
        assert_eq!(pick(&half, None), Some("dell"));

        // Two refs resolving to the same display never match.
        let twice = with_when("twice", &["name:dell", "name:dell"], false);
        assert!(twice.when.as_ref().unwrap().score(&office, &cfg).is_none());

        // Ties: the active profile, then the first name.
        let t1 = with_when("b-train", &["uuid:LAPTOP"], true);
        let t2 = with_when("a-train", &["uuid:LAPTOP"], true);
        let tied = vec![t1, t2];
        assert_eq!(
            pick_for_displays(&tied, &alone, &cfg, None).map(|p| p.name.as_str()),
            Some("a-train")
        );
        assert_eq!(
            pick_for_displays(&tied, &alone, &cfg, Some("b-train")).map(|p| p.name.as_str()),
            Some("b-train")
        );

        // Written for the connected displays; round-trips through TOML.
        let here = Profile {
            when: Some(ProfileCondition::for_displays(&office)),
            ..base()
        };
        assert_eq!(
            pick_for_displays(std::slice::from_ref(&here), &office, &cfg, None),
            Some(&here)
        );
        assert!(here.when.as_ref().unwrap().score(&half, &cfg).is_none());
        let text = here.to_toml().unwrap();
        assert!(text.contains("[when]") && !text.contains("exact"), "{text}");
        assert_eq!(Profile::from_toml(&text).unwrap(), here);
        assert_eq!(
            topology_key(&office),
            topology_key(&office.iter().rev().cloned().collect::<Vec<_>>())
        );
    }
}
