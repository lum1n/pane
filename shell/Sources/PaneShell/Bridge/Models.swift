import CoreGraphics
import Foundation

// Mirrors of the JSON types in crates/pane-core (snapshot.rs, profile.rs,
// tree.rs). Field names follow the Rust (snake_case) wire format.

struct PRect: Codable, Equatable {
    var x: Double
    var y: Double
    var w: Double
    var h: Double

    var cg: CGRect { CGRect(x: x, y: y, width: w, height: h) }
}

struct SnapTile: Codable, Equatable {
    var wid: UInt32?
    var bundle_id: String
    var title: String
    var rect: PRect
    var focused: Bool
    var floating: Bool
    var pending: Bool
}

struct SnapDisplay: Codable, Equatable {
    var id: String
    var name: String
    var frame: PRect
    var visible_frame: PRect
    var is_main: Bool
    var rank: Int
    var visible_workspace: String?
    /// Its `[workspace_names]` name, if it has one.
    var visible_workspace_title: String?
    var focused: Bool
    var tiles: [SnapTile]
}

struct SnapWorkspace: Codable, Equatable {
    var id: String
    /// Name within its display ("2").
    var name: String
    /// Display it is on now.
    var display: String
    /// Display it belongs to.
    var home: String
    /// Hosted here while its own display is unplugged.
    var guest: Bool
    /// "2", or "DELL U2720Q: 2" for guests.
    var label: String
    /// Its `[workspace_names]` name ("web"), if it has one.
    var title: String?
    /// Pass as `name` to the `workspace` command.
    var target: String
    var visible: Bool
    var windows: Int
}

struct Snapshot: Codable, Equatable {
    var displays: [SnapDisplay]
    var workspaces: [SnapWorkspace]
    var focused_display: String?
    var focused_window: UInt32?
    var config_error: String?
    /// Profile applied last; stays until another is applied.
    var active_profile: String?
    var profiles: [String]
    /// Profiles whose `[when]` matches the connected displays.
    var desk_profiles: [String]?
    /// The desk no longer matches the saved active profile.
    var profile_drift: Bool?
    var ax_trusted: Bool
    var appearance: SnapAppearance?
    var scratchpads: [SnapScratchpad]?
}

/// `snapshot::SnapAppearance`: focus border and dimming.
struct SnapScratchpad: Codable, Equatable {
    var name: String
    var app: String
    var key: String?
    var size: String?
    var shown: Bool
}

struct SnapAppearance: Codable, Equatable {
    var border_width: Double
    /// RGBA in 0...1; nil means the system accent colour.
    var border_color: [Double]?
    var dim_unfocused: Double
    /// Draw app icons on the tiles of the menu bar icon.
    var app_icons: Bool?
}

struct AppSlot: Codable, Equatable, Hashable {
    var bundle_id: String
    var title: String?
    var launch_args: [String]?
}

/// `tree::SerNode`, tagged by "type".
indirect enum SerNode: Codable, Equatable {
    case container(orientation: String, layout: String, weights: [Double], children: [SerNode])
    case window(id: UInt32)
    case slot(AppSlot)

    static var empty: SerNode { .container(orientation: "horizontal", layout: "tiles", weights: [], children: []) }

    private enum K: String, CodingKey {
        case type, orientation, layout, weights, children, id, bundle_id, title, launch_args
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: K.self)
        switch try c.decode(String.self, forKey: .type) {
        case "container":
            self = .container(
                orientation: try c.decodeIfPresent(String.self, forKey: .orientation) ?? "horizontal",
                layout: try c.decodeIfPresent(String.self, forKey: .layout) ?? "tiles",
                weights: try c.decodeIfPresent([Double].self, forKey: .weights) ?? [],
                children: try c.decodeIfPresent([SerNode].self, forKey: .children) ?? [])
        case "window":
            self = .window(id: try c.decode(UInt32.self, forKey: .id))
        default:
            self = .slot(AppSlot(
                bundle_id: try c.decode(String.self, forKey: .bundle_id),
                title: try c.decodeIfPresent(String.self, forKey: .title),
                launch_args: try c.decodeIfPresent([String].self, forKey: .launch_args)))
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        switch self {
        case let .container(o, l, w, ch):
            try c.encode("container", forKey: .type)
            try c.encode(o, forKey: .orientation)
            try c.encode(l, forKey: .layout)
            try c.encode(w, forKey: .weights)
            try c.encode(ch, forKey: .children)
        case let .window(id):
            try c.encode("window", forKey: .type)
            try c.encode(id, forKey: .id)
        case let .slot(s):
            try c.encode("slot", forKey: .type)
            try c.encode(s.bundle_id, forKey: .bundle_id)
            try c.encodeIfPresent(s.title, forKey: .title)
            if let a = s.launch_args, !a.isEmpty { try c.encode(a, forKey: .launch_args) }
        }
    }

    var children: [SerNode] {
        if case let .container(_, _, _, ch) = self { return ch }
        return []
    }

    func node(at path: [Int]) -> SerNode? {
        var cur = self
        for i in path {
            let ch = cur.children
            guard i < ch.count else { return nil }
            cur = ch[i]
        }
        return cur
    }
}

struct ProfileDisplay: Codable, Equatable {
    var display: String
    /// UUID of the screen the entry was captured on, tried before `display`
    /// (omitted when unset). Kept here so saving from the editor keeps it.
    var uuid: String? = nil
    var workspace: String
    var tree: SerNode
    /// Shown on its display after applying (omitted when false).
    var visible: Bool?

    var isVisible: Bool { visible ?? false }
}

/// `[when]`: the displays a profile applies itself on.
struct ProfileCondition: Codable, Equatable {
    var displays: [String]
    /// No other display connected (omitted when true).
    var exact: Bool?
}

struct Profile: Codable, Equatable {
    var name: String
    var version: Int = 1
    /// Kept as is so saving from the editor does not drop it.
    var when: ProfileCondition?
    var display: [ProfileDisplay]
}

/// `drift::EntryDiff`: one (display, workspace) of a profile against the desk.
struct EntryDiff: Codable, Equatable {
    var display: String
    var workspace: String
    /// Index into `ProfileDiff.saved.display`.
    var saved: Int?
    /// Index into `ProfileDiff.updated.display`; nil when the update drops it.
    var updated: Int?
    /// The workspace as it is on the desk now, if it holds anything.
    var live: SerNode?
    /// unchanged, changed, added, removed or not_connected.
    var change: String
    var added_apps: [String]?
    var removed_apps: [String]?
    var arrangement: Bool?
    var sizes: Bool?

    var added: [String] { added_apps ?? [] }
    var removed: [String] { removed_apps ?? [] }
}

/// `drift::ProfileDiff`: how the desk differs from a saved profile.
struct ProfileDiff: Codable, Equatable {
    var name: String
    var saved: Profile
    /// What “Update Profile” saves.
    var updated: Profile
    var entries: [EntryDiff]
    var drifted: Bool
}

enum Reply {
    case ok(Any?)
    case error(String)
}
