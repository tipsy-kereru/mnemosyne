"""Textual app for ``mnemosyne graph view``: a rotating 3D point cloud of the graph."""

from __future__ import annotations

from rich.color import Color
from rich.segment import Segment
from rich.style import Style
from rich.text import Text
from textual import events
from textual.app import App, ComposeResult
from textual.binding import Binding
from textual.containers import Horizontal, VerticalScroll
from textual.message import Message
from textual.strip import Strip
from textual.widget import Widget
from textual.widgets import Input, Static

from mnemosyne.graph.cloud import Camera, Cloud, Frame, pick, render, search

FPS = 15
SPIN_STEP = 0.02  # radians per frame
MAX_NEIGHBORS_LISTED = 12
HELP = (
    "drag ←→↑↓ rotate  wheel +/- zoom\n"
    "space spin  tab type  / search\n"
    "n next match  click select\n"
    "esc clear  q quit"
)


class CloudView(Widget, can_focus=True):
    DEFAULT_CSS = "CloudView { width: 1fr; height: 1fr; }"

    class Changed(Message):
        """Selection or type focus changed."""

    def __init__(self, cloud: Cloud) -> None:
        super().__init__()
        self.cloud = cloud
        self.camera = Camera()
        self.spin = True
        self.focus_type: str | None = None
        self.selected: int | None = None
        self._frame: Frame | None = None
        self._styles: dict[tuple, Style] = {}
        self._drag: tuple[int, int, bool] | None = None  # x, y, moved

    def on_mount(self) -> None:
        self.set_interval(1 / FPS, self._tick)

    def _tick(self) -> None:
        if self.spin and self._drag is None:
            self.camera.yaw += SPIN_STEP
            self.redraw()

    def redraw(self) -> None:
        width, height = self.size
        if width and height:
            self._frame = render(
                self.cloud, self.camera, width, height,
                focus_type=self.focus_type, selected=self.selected,
            )
            self.refresh()

    def on_resize(self, event: events.Resize) -> None:
        self.redraw()

    def _style(self, fg, bg) -> Style:
        key = (fg, bg)
        style = self._styles.get(key)
        if style is None:
            style = Style(
                color=Color.from_rgb(*fg) if fg else None,
                bgcolor=Color.from_rgb(*bg) if bg else None,
            )
            self._styles[key] = style
        return style

    def render_line(self, y: int) -> Strip:
        width = self.size.width
        base = self.rich_style
        frame = self._frame
        if frame is None or y >= frame.height:
            return Strip.blank(width, base)
        segments = [Segment(text, base + self._style(fg, bg)) for text, fg, bg in frame.rows[y]]
        return Strip(segments).adjust_cell_length(width, base)

    # -- interaction ----------------------------------------------------------

    def rotate(self, d_yaw: float, d_pitch: float) -> None:
        self.camera.yaw += d_yaw
        self.camera.pitch = max(-1.4, min(1.4, self.camera.pitch + d_pitch))
        self.redraw()

    def zoom(self, factor: float) -> None:
        self.camera.zoom = max(0.3, min(8.0, self.camera.zoom * factor))
        self.redraw()

    def select(self, index: int | None) -> None:
        self.selected = index
        if index is not None:
            self.spin = False  # hold still so the edges can be read
        self.redraw()
        self.post_message(self.Changed())

    def set_focus_type(self, focus_type: str | None) -> None:
        self.focus_type = focus_type
        self.redraw()
        self.post_message(self.Changed())

    def on_mouse_down(self, event: events.MouseDown) -> None:
        self._drag = (event.x, event.y, False)
        self.capture_mouse()

    def on_mouse_move(self, event: events.MouseMove) -> None:
        if self._drag is None:
            return
        x0, y0, _ = self._drag
        if (event.x, event.y) != (x0, y0):
            self._drag = (event.x, event.y, True)
            self.rotate((event.x - x0) * 0.05, (event.y - y0) * 0.1)

    def on_mouse_up(self, event: events.MouseUp) -> None:
        self.release_mouse()
        drag, self._drag = self._drag, None
        if drag is not None and not drag[2] and self._frame is not None:
            self.select(pick(self.cloud, self._frame, event.x, event.y, self.focus_type))

    def on_mouse_scroll_up(self, event: events.MouseScrollUp) -> None:
        self.zoom(1.15)

    def on_mouse_scroll_down(self, event: events.MouseScrollDown) -> None:
        self.zoom(1 / 1.15)


class GraphViewApp(App):
    TITLE = "mnemosyne graph view"
    CSS = """
    Screen { background: #07080c; }
    #panel { width: 40; padding: 0 1; border-left: solid #2a2d36; }
    #search { dock: bottom; display: none; }
    """
    BINDINGS = [
        Binding("q", "quit", "Quit"),
        Binding("space", "spin", "Spin"),
        Binding("left", "rotate(-0.15, 0)", show=False),
        Binding("right", "rotate(0.15, 0)", show=False),
        Binding("up", "rotate(0, -0.12)", show=False),
        Binding("down", "rotate(0, 0.12)", show=False),
        Binding("plus,equals_sign", "zoom(1.15)", show=False),
        Binding("minus", "zoom(0.87)", show=False),
        Binding("tab", "cycle_type(1)", priority=True, show=False),
        Binding("shift+tab", "cycle_type(-1)", priority=True, show=False),
        Binding("slash", "search", show=False),
        Binding("n", "next_match", show=False),
        Binding("escape", "clear", priority=True, show=False),
    ]

    def __init__(self, cloud: Cloud) -> None:
        super().__init__()
        self.cloud = cloud
        self.view = CloudView(cloud)
        self.matches: list[int] = []
        self.match_index = 0
        self.status = ""

    def compose(self) -> ComposeResult:
        with Horizontal():
            yield self.view
            with VerticalScroll(id="panel"):
                yield Static(id="info")
        yield Input(placeholder="search entity names, Enter to jump", id="search")

    def on_mount(self) -> None:
        self.view.focus()
        self._update_panel()

    # -- actions --------------------------------------------------------------

    def action_spin(self) -> None:
        self.view.spin = not self.view.spin

    def action_rotate(self, d_yaw: float, d_pitch: float) -> None:
        self.view.rotate(d_yaw, d_pitch)

    def action_zoom(self, factor: float) -> None:
        self.view.zoom(factor)

    def action_cycle_type(self, step: int) -> None:
        cycle = [None, *self.cloud.type_order]
        current = cycle.index(self.view.focus_type)
        self.view.set_focus_type(cycle[(current + step) % len(cycle)])

    def action_search(self) -> None:
        box = self.query_one("#search", Input)
        box.display = True
        box.focus()

    def action_next_match(self) -> None:
        if self.matches:
            self.match_index = (self.match_index + 1) % len(self.matches)
            self._jump()

    def action_clear(self) -> None:
        box = self.query_one("#search", Input)
        if box.display:
            box.display = False
            self.view.focus()
            return
        self.status = ""
        self.view.select(None)

    def on_input_submitted(self, event: Input.Submitted) -> None:
        event.input.display = False
        self.view.focus()
        self.matches = search(self.cloud, event.value)
        self.match_index = 0
        if self.matches:
            self._jump()
        else:
            self.status = f"no match for {event.value!r}"
            self._update_panel()

    def _jump(self) -> None:
        self.status = f"match {self.match_index + 1}/{len(self.matches)}"
        self.view.select(self.matches[self.match_index])

    def on_cloud_view_changed(self, event: CloudView.Changed) -> None:
        self._update_panel()

    # -- side panel -----------------------------------------------------------

    def _update_panel(self) -> None:
        cloud, view = self.cloud, self.view
        text = Text()
        text.append("Mnemosyne graph\n", style="bold")
        text.append(f"{len(cloud.ids):,} nodes · {cloud.edge_count:,} edges\n\n", style="dim")
        for t in cloud.type_order:
            focused = view.focus_type == t
            dimmed = view.focus_type is not None and not focused
            text.append("▶ " if focused else "  ")
            text.append("● ", style=Style(color=Color.from_rgb(*cloud.colors[t]), dim=dimmed))
            text.append(f"{t:<14}{cloud.type_counts[t]:>7,}\n", style="dim" if dimmed else "")
        if not cloud.ids:
            text.append("(empty graph)\n", style="dim")

        i = view.selected
        if i is not None:
            text.append("\n")
            text.append(f"{cloud.names[i]}\n", style="bold")
            text.append(f"{cloud.types[i]} · {cloud.degree(i)} links\n", style="dim")
            for j, relation, outgoing in cloud.links[i][:MAX_NEIGHBORS_LISTED]:
                text.append("→ " if outgoing else "← ", style="dim")
                text.append(f"{relation} · ")
                color = Color.from_rgb(*cloud.colors[cloud.types[j]])
                text.append(f"{cloud.names[j]}\n", style=Style(color=color))
            hidden = cloud.degree(i) - MAX_NEIGHBORS_LISTED
            if hidden > 0:
                text.append(f"… +{hidden} more\n", style="dim")
        if self.status:
            text.append(f"\n{self.status}\n", style="italic")
        text.append(f"\n{HELP}", style="dim")
        self.query_one("#info", Static).update(text)


def run(cloud: Cloud) -> None:
    GraphViewApp(cloud).run()
