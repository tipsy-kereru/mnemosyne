"""Textual app for ``mnemosyne graph view``: a rotating 3D point cloud of the graph."""

from __future__ import annotations

import asyncio
from collections.abc import Callable

from rich.color import Color
from rich.segment import Segment
from rich.style import Style
from rich.text import Text
from textual import events
from textual.app import App, ComposeResult
from textual.binding import Binding
from textual.containers import Horizontal, Vertical
from textual.message import Message
from textual.strip import Strip
from textual.widget import Widget
from textual.widgets import Button, Input, OptionList, Static
from textual.widgets.option_list import Option

from mnemosyne.graph.cloud import Camera, Cloud, Frame, pick, render, search

FPS = 15
SPIN_STEP = 0.02  # radians per frame
MAX_NEIGHBORS_LISTED = 8
MAX_RESULTS_LISTED = 200
PANEL_TEXT_WIDTH = 43  # panel width minus padding and border
LIST_TEXT_WIDTH = 37  # the entity list draws its own border
HELP = (
    "drag ←→↑↓ rotate  wheel +/- zoom\n"
    "space spin  tab type  / search\n"
    "list: ↑↓ preview  enter/click pick\n"
    "esc back, then clear  q quit"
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


class GraphViewApp(App[str | None]):
    TITLE = "mnemosyne graph view"
    CSS = """
    Screen { background: #07080c; }
    #panel { width: 46; padding: 0 1; border-left: solid #2a2d36; }
    #modes { height: 1; margin-bottom: 1; }
    #modes Button { width: 1fr; min-width: 0; height: 1; padding: 0; border: none; }
    #modes #experience { width: 15; }
    #modes Button.current { color: #07080c; background: #81c7f5; text-style: bold; }
    #modes Button:focus { text-style: underline bold; }
    #search { margin-top: 1; }
    #results { height: 1fr; min-height: 4; background: #07080c; }
    #detail { height: auto; max-height: 12; }
    """
    BINDINGS = [
        Binding("q", "quit", "Quit"),
        Binding("f1", "show_graph('knowledge')", "Knowledge", priority=True),
        Binding("f2", "show_graph('experience')", "Experience", priority=True),
        Binding("f3", "show_graph('combined')", "Combined", priority=True),
        Binding("f5", "show_graph", "Reload", priority=True),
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
        Binding("escape", "clear", priority=True, show=False),
    ]

    def __init__(self, cloud: Cloud, *, mode: str = "knowledge",
                 loader: Callable[[str], Cloud] | None = None) -> None:
        super().__init__()
        self.cloud = cloud
        self.graph_mode = mode
        self._load_graph = loader
        self.view = CloudView(cloud)
        self._listed_type: str | None = None  # type filter the entity list was built for

    def compose(self) -> ComposeResult:
        with Horizontal():
            yield self.view
            with Vertical(id="panel"):
                if self._load_graph:
                    with Horizontal(id="modes"):
                        for key, mode in enumerate(("knowledge", "experience", "combined"), 1):
                            yield Button(f"F{key} {mode.title()}", id=mode,
                                         classes="current" if mode == self.graph_mode else "")
                yield Static(id="summary")
                prompt = "/ search name, agent, role, outcome" if self._load_graph else "/ search entity names"
                yield Input(placeholder=prompt, id="search")
                yield Static(id="results-title")
                yield OptionList(id="results")
                yield Static(id="detail")
                help_text = "F5 reload   @ agent role\n" + HELP if self._load_graph else HELP
                yield Static(Text(help_text, style="dim"), id="help")

    def on_mount(self) -> None:
        self.view.focus()
        self._update_panel()
        self._refresh_results()

    # -- actions --------------------------------------------------------------

    async def on_button_pressed(self, event: Button.Pressed) -> None:
        await self.action_show_graph(event.button.id)

    async def action_show_graph(self, mode: str | None = None) -> None:
        if self._load_graph is None:
            return
        from mnemosyne.experience.graph import ProjectViewError

        mode = mode or self.graph_mode
        try:
            cloud = await asyncio.to_thread(self._load_graph, mode)
        except ProjectViewError as exc:
            # Do not leave the last authorized snapshot visible after a denial.
            self.exit(str(exc))
            return
        self.graph_mode = mode
        for button in self.query("#modes Button"):
            button.set_class(button.id == mode, "current")
        self.view.focus()
        self.cloud = self.view.cloud = cloud
        self.view.selected = self.view.focus_type = None
        self.query_one("#search", Input).value = ""
        self._refresh_results()
        self._update_panel()
        self.view.redraw()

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
        self.query_one("#search", Input).focus()

    def action_clear(self) -> None:
        if not self.view.has_focus:
            self.view.focus()  # leave the search box or list; keep the selection
            return
        self.view.select(None)

    # -- entity list ----------------------------------------------------------

    def on_input_changed(self, event: Input.Changed) -> None:
        self._refresh_results()

    def on_input_submitted(self, event: Input.Submitted) -> None:
        results = self.query_one("#results", OptionList)
        if results.option_count:
            results.focus()
            results.highlighted = 0
            self.view.select(int(results.get_option_at_index(0).id))

    def on_option_list_option_highlighted(self, event: OptionList.OptionHighlighted) -> None:
        # Preview while browsing with ↑↓, but not while the list is rebuilt under typing.
        if event.option_list.has_focus:
            self.view.select(int(event.option.id))

    def on_option_list_option_selected(self, event: OptionList.OptionSelected) -> None:
        self.view.select(int(event.option.id))

    def _refresh_results(self) -> None:
        cloud, focus_type = self.cloud, self.view.focus_type
        query = self.query_one("#search", Input).value
        matches = search(cloud, query, focus_type)
        options = []
        for i in matches[:MAX_RESULTS_LISTED]:
            suffix = f"  {cloud.types[i]} · {cloud.degree(i)}"
            line = Text(cloud.names[i] or "(unnamed)", style=self._type_style(cloud.types[i]))
            line.truncate(max(8, LIST_TEXT_WIDTH - len(suffix)), overflow="ellipsis")
            line.append(suffix, style="dim")
            options.append(Option(line, id=str(i)))
        self.query_one("#results", OptionList).set_options(options)
        self._listed_type = focus_type

        count = len(matches)
        if query.strip():
            noun = "match" if count == 1 else "matches"
        elif self._load_graph:
            noun = "node" if count == 1 else "nodes"
        else:
            noun = "entity" if count == 1 else "entities"
        title = f"{count:,} {noun}"
        title += f" · {focus_type or 'all types'}"
        if len(matches) > MAX_RESULTS_LISTED:
            title += f" · first {MAX_RESULTS_LISTED}"
        self.query_one("#results-title", Static).update(Text(title, style="dim"))

    def on_cloud_view_changed(self, event: CloudView.Changed) -> None:
        if self.view.focus_type != self._listed_type:
            self._refresh_results()
        self._update_panel()

    # -- side panel -----------------------------------------------------------

    def _type_style(self, entity_type: str, dim: bool = False) -> Style:
        return Style(color=Color.from_rgb(*self.cloud.colors[entity_type]), dim=dim)

    def _update_panel(self) -> None:
        cloud, view = self.cloud, self.view
        title = f"Mnemosyne · {self.graph_mode.title()}" if self._load_graph else "Mnemosyne graph"
        summary = Text(title + "\n", style="bold")
        node_label = "node" if len(cloud.ids) == 1 else "nodes"
        edge_label = "edge" if cloud.edge_count == 1 else "edges"
        summary.append(f"{len(cloud.ids):,} {node_label} · {cloud.edge_count:,} {edge_label}", style="dim")
        for k, t in enumerate(cloud.type_order):  # two legend columns
            focused = view.focus_type == t
            dimmed = view.focus_type is not None and not focused
            summary.append("\n" if k % 2 == 0 else " ")
            summary.append("▶" if focused else " ")
            summary.append("●", style=self._type_style(t, dimmed))
            count = f" {t[:10]:<10}{cloud.type_counts[t]:>7,}"
            summary.append(count, style="dim" if dimmed else "")
        if not cloud.ids:
            empty = "No visible experience yet" if self.graph_mode == "experience" else "(empty graph)"
            summary.append("\n" + empty, style="dim")
        self.query_one("#summary", Static).update(summary)

        detail = Text()
        i = view.selected
        if i is None:
            detail.append("click a point or pick from the list", style="dim")
        else:
            name = Text(cloud.names[i], style="bold")
            if cloud.ids[i] in cloud.step_details:
                name.truncate(PANEL_TEXT_WIDTH, overflow="ellipsis")
                name.append("\n" + cloud.step_details[cloud.ids[i]], style="none")
            detail.append_text(name)
            link_label = "link" if cloud.degree(i) == 1 else "links"
            detail.append(f"\n{cloud.types[i]} · {cloud.degree(i)} {link_label}", style="dim")
            for j, relation, outgoing in cloud.links[i][:MAX_NEIGHBORS_LISTED]:
                line = Text("→ " if outgoing else "← ", style="dim")
                line.append(f"{relation} · ")
                line.append(cloud.names[j], style=self._type_style(cloud.types[j]))
                line.truncate(PANEL_TEXT_WIDTH, overflow="ellipsis")
                detail.append("\n")
                detail.append_text(line)
            hidden = cloud.degree(i) - MAX_NEIGHBORS_LISTED
            if hidden > 0:
                detail.append(f"\n… +{hidden} more", style="dim")
        self.query_one("#detail", Static).update(detail)


def run(cloud: Cloud, *, mode: str = "knowledge",
        loader: Callable[[str], Cloud] | None = None) -> None:
    error = GraphViewApp(cloud, mode=mode, loader=loader).run()
    if error:
        raise SystemExit(error)
