# Outliner and breadcrumbs

Open **View → Outliner**, or search for **Toggle Outliner** in the command palette.
The Outliner is a separate, movable, resizable floating window for the entire
workspace. Its position and size are remembered while the application runs.
It can also be bound with
`keybind = ctrl+alt+o=toggle_outliner`; no shortcut is assigned by default.

Turn on **Keep open** in the Outliner header to keep the window visible when
Rustty loses focus. The Outliner then follows the normal window order, so other
windows can cover it. Rustty remembers the toggle until it quits.

When more than one window is included, each has a root row named
`Window N · <active tab name>`. With just one included window, that level is omitted.
The Quick Terminal appears after its first use in the current application session
and stays listed while hidden; an unused Quick Terminal does not add a window level.
Within each window, the hierarchy includes only the levels present:

- One tab without quads: panels.
- One tab with quads: quads → panels.
- Multiple tabs: tabs → optional quads → panels.

Panels use the same directory basename as their on-screen labels. A quad lists its
distinct panel names in alphabetical order, separated by commas, whether expanded
or collapsed. Tab rows show `Cmd+N` followed by the tab name, without activity counts
or repeated zoom suffixes. Tab accents carry through their descendants.

Search for **Toggle Pin** in the command palette to pin or unpin the focused panel.
It can also be bound with `keybind = ctrl+alt+p=toggle_pin`; no shortcut is assigned
by default. Pinned panels appear in a numbered section above the tree. On macOS,
Cmd+Shift+1 through Cmd+Shift+9 focus the corresponding pinned panel, even with
the Outliner closed or its search field focused. A missing pin number leaves
focus unchanged. Custom bindings can use `goto_pin:N` with a positive pin number.
macOS screenshot shortcuts may intercept Cmd+Shift+3, 4, or 5 before Rustty receives them.

Pin navigation keeps the quad-zoom mode from where you started, including when the
pin is in another tab or window. If its shortcut overlaps the quad-peek modifiers,
selecting a pin ends the peek and restores quad zoom around the pinned panel when
it was enabled before the prefix. A missing pin leaves the peek active until you
release the modifiers.

Configure each pin shortcut with a `keybind` entry. For example, move pin 1 to
Ctrl+Alt+1 and disable its default shortcut:

```ini
keybind = cmd+shift+1=unbind
keybind = ctrl+alt+1=goto_pin:1
```

Repeat for other pin numbers. Adding a new shortcut keeps the default unless you
unbind it; assigning another action to the same shortcut replaces it. Numbers
above 9 also work, for example `keybind = ctrl+alt+0=goto_pin:10`. Reload the
configuration with Cmd+Shift+, on macOS, or **Reload Configuration** in the command
palette. The configured shortcuts also work while the Outliner's search is focused.

Each pin shows a neutral breadcrumb omitting the Window level, making panels
with matching names distinguishable. Click a breadcrumb level to select it using
the tree's navigation rules. A neutral pin also marks the panel
in the tree and beside its terminal label, or in its corner while the label is hidden.

New pins are appended to the list. Drag a pin's number to change its order and shortcut
number; a focused number also supports Alt+↑/↓. The number shows an open-hand cursor
for dragging, while the pin icon shows a pointing hand for clicking to unpin.
Clicking the pin icon or toggling an existing pin removes it. Pins and their order
are saved with the workspace, and closing a panel removes its pin.

With the Outliner focused, press `/` to open a search field at the bottom.
Search ignores case and permits gaps between letters. Matched characters in panel
names are highlighted. The funnel button filters for panels with agents and
combines with text search. Panels reporting OSC 9;4 progress appear in this
filter with their current work state. Completed entries clear when visited,
and stale progress expires after 15 seconds.

With a filter active, matching panels share window, tab, and quad rows where
they have common ancestors. Use the disclosure buttons to collapse or expand
these branches. They start expanded and follow the order of their best match.
An individual match keeps its breadcrumb. Pins stay above the results, with the
idle Quick Terminal hidden while the agent filter is active.

Hover over a panel row to see any context, program status, or user variables
reported by that panel. The tooltip lists keys and values under OSC 3008,
OSC 7501, and OSC 1337 headings.

Use `outliner-metadata-icon` to display icons after a panel's name. For an
OSC 1337 user variable called `ci-status`, add these rules to your Rustty config.

```ini
outliner-metadata-icon = ci-status = failure => ❌
outliner-metadata-icon = ci-status = success => ✅
outliner-metadata-icon = ci-status = pending => ⏳
```

The first matching rule for each key wins. Icons follow the order in which keys
first appear. Values match exactly by default. Prefix a pattern with `regex:`
to use Rust regex syntax, for example `regex:^pending-[0-9]+$`. Use `exact:` for
values that begin with `regex:`, and double quotes to preserve surrounding
spaces. An empty `outliner-metadata-icon =` clears earlier rules.

Bare keys and `1337.<key>` read user variables. `3008.<field>` reads the nearest
active context that reports the field. `3008.end.<field>` reads the last ended
context. `7501.<field>` reads the most urgent program status record, with
`progress` expressed as a number from 0 to 100.

Hold **Command** (**Control** on Windows) while hovering an Outliner row or a pin's
breadcrumb to preview it immediately. Pressing the modifier after the pointer is
already over an entry works too. Release it to return to the last selected
panel, restoring its tab and zoom. Moving outside the Outliner keeps the current
preview until release. Clicking or selecting an entry makes that selection
permanent. The header's **Cmd: hover** hint (**Ctrl** on Windows) changes to
**Cmd: preview** while the key is held, with a tooltip explaining the controls.

Breadcrumbs represent quads with just their position icon and zoom indicator;
quad names remain visible in the tree. Tab breadcrumbs show just the tab name;
their `Cmd+N` shortcuts remain in the tree and tooltips. Other repeated names
appear only at their deepest level, keeping each ancestor's icon available for navigation.
Panel rows in the Outliner tree, tab previews, and breadcrumbs also prefix the
name with the agent's current Stream Deck status symbol and color when present.
The position icon, status symbol, and name have separate spacing; tooltips name
the agent state. Visiting a completed agent changes its symbol to idle, matching
the Stream Deck.

Every panel has its own row in the tree and search results, even when names match.
Clicking anywhere in a result's breadcrumb selects that panel. Pins retain their
individual entries and order.

Pins and filtered results also show agent status and configured metadata icons
for sibling panels after the breadcrumb as space allows. Siblings share the
same quad, or the same tab when there is no quad. Hover an icon to identify its
panel, and click it to focus that panel even when it is hidden by the filter.

`Ctrl+N` and `Ctrl+P` select the next or previous match, wrapping at either end.
The terminal follows selection changes while keyboard input stays in the Outliner.
Opening search or editing the query does not select a result or change terminal
focus; clicking a result selects and focuses it while keeping search open.

Enter, Escape, and `Ctrl+[` focus the selected result and exit search. With no
selection, they exit without changing focus. The `×` button closes search without
changing panel focus.

A square icon maps each panel's position within its parent using a filled shape.
Quad icons use the same geometry with an outlined position shape and map the quad's
position within the tab. Corner brackets mark zoom while
preserving this position map: brackets around a quad mean quad zoom, brackets
around a panel mean panel zoom, and brackets around both mean a panel zoomed within
a quad. Tooltips name the exact zoom state.

The tab bar uses compact zoom symbols: an empty square for quad zoom, a filled
square for panel zoom, and a filled square inside an empty square for panel zoom
within a quad. The same symbols appear in a single-tab window's header.

The focused panel has a solid accent background in the tree, the Pinned section,
and filtered results. When a different panel shares the focused quad, its compact
breadcrumb is highlighted through the quad icon, with its own icon and name
in their usual colors. In a tree, the focused panel's window, tab, and quad
have a subtle accent background and an accent line. Focus changes scroll only
when the deepest visible highlighted entry is outside the viewport, moving just
enough to reveal it.
Collapsed branches stay collapsed; the entry may be a quad or tab instead of
the panel. Ordinary scrolling remains under your control.

In the unfiltered tree, windows and tabs initially expand to show quads with their
panels collapsed, or panels directly where there are no quads. Click a branch's
`+` or `−` button to expand or collapse one level; Shift-click applies the same change
to all its descendants. These buttons only change the tree's visibility, leaving
terminal focus and zoom alone. Expansion is preserved when panel focus changes
and when the Outliner is reopened.
Expanded quads show only their icon, letting the panel entries provide the text;
collapsed quads show their label.

Clicking the focused panel or one of its ancestors leaves focus and zoom alone.
Clicking another window, tab, quad, or panel selects its first descendant panel and
reveals it, unwinding panel zoom or moving quad zoom when needed. The terminal window
is brought forward, including minimized windows and the hidden Quick Terminal.
The Outliner keeps the last terminal's focus trail while you interact with it.
Closing it leaves all terminal windows and panels intact.

The window header shows a breadcrumb beside the window controls, before the tabs
when multiple tabs are present. It shows the focused quad (if present) and panel
using the same compact icons and panel names. It omits the tab name and shows
the same clickable sibling icons as pinned rows, even when the Outliner is closed.
Tabs scroll horizontally when space is tight; the new-tab button stays accessible.

For a disposable native check with screenshots, run:

```sh
RUSTTY_SMOKE_DIR=/tmp/rustty-outliner-check RUSTTY_SMOKE_OFFSCREEN=1 \
  RUSTTY_SMOKE_OUTLINER=1 target/debug/rustty --config-file=/tmp/empty-rustty.conf
```

The fixture uses its own workspace and quiet child processes, disables USB, and
checks pinning and drag order, fuzzy search, disclosure controls, navigation, zoom,
native movement/resizing, quick-terminal visibility,
terminal typing, and input isolation between native windows.
Offscreen runs keep all native windows hidden and simulate focus inside the fixture;
the report marks native focus and minimization checks as skipped. Omit
`RUSTTY_SMOKE_OFFSCREEN` only for an attended run on an idle desktop, since the
foreground checks repeatedly show and focus windows.
