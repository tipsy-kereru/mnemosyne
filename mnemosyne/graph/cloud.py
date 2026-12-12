"""Point-cloud layout and braille rasteriser behind ``mnemosyne graph view``.

Pure stdlib; the Textual app that drives it lives in ``view.py``. Each terminal
cell holds one braille glyph (2x4 dots): the glyph colour is the mean colour of
the points in the cell and the cell background is a blurred copy of those
colours, which reads as a glow.
"""

from __future__ import annotations

import math
import random
import unicodedata
import zlib
from dataclasses import dataclass, field
from itertools import accumulate

from mnemosyne.graph.knowledge_graph import _ISOLATION_PARAMS, _isolation_clause

RGB = tuple[int, int, int]
Run = tuple[str, RGB | None, RGB | None]  # text, foreground, background

PALETTE: tuple[RGB, ...] = (
    (255, 183, 77), (79, 195, 247), (129, 199, 132), (240, 98, 146),
    (186, 104, 200), (255, 138, 101), (77, 208, 225), (220, 231, 117),
    (161, 136, 127), (144, 164, 174), (255, 241, 118), (121, 134, 203),
)
EDGE_COLOR: RGB = (235, 235, 235)
HUB_LABEL_COLOR: RGB = (205, 205, 205)
SELECTED_COLOR: RGB = (255, 255, 255)

CORE_RADIUS = 0.6  # radius of the largest type's cluster
ORBIT = 1.35  # distance of the other type clusters from the origin
SMOOTH_PASSES = 3
SMOOTH_ALPHA = 0.4
DIM = 0.12  # brightness of types outside the focused one
GLOW_MAX = 64  # brightest background a glow can reach
GLOW_KNEE = 6000.0  # blurred colour sum at which the glow is half of GLOW_MAX
MAX_EDGES_DRAWN = 200

# Braille dot bit for (row % 4, column % 2) inside one cell.
_DOT_BITS = ((0x01, 0x08), (0x02, 0x10), (0x04, 0x20), (0x40, 0x80))


@dataclass
class Cloud:
    ids: list[str]
    names: list[str]
    types: list[str]
    links: list[list[tuple[int, str, bool]]]  # per node: (other, relation, outgoing)
    edge_count: int
    type_order: list[str]  # most common first
    type_counts: dict[str, int]
    colors: dict[str, RGB]
    positions: list[tuple[float, float, float]] = field(default_factory=list)
    anchors: dict[str, tuple[float, float, float]] = field(default_factory=dict)
    radius: float = 1.0  # distance of the farthest point from the origin
    by_degree: list[int] = field(default_factory=list)  # node indices, busiest first
    step_details: dict[str, str] = field(default_factory=dict)

    def degree(self, i: int) -> int:
        return len(self.links[i])


@dataclass
class Camera:
    yaw: float = 0.6
    pitch: float = 0.35
    zoom: float = 1.0


@dataclass
class Frame:
    rows: list[list[Run]]
    proj: list[tuple[int, int, float]]  # per node: dot column, dot row, depth
    width: int
    height: int


def load_cloud(conn) -> Cloud:
    """Read every visible entity and relation and lay them out."""
    clause = _isolation_clause()
    entities = conn.execute(
        f"SELECT id, type, name FROM entities WHERE {clause} ORDER BY id",
        _ISOLATION_PARAMS,
    ).fetchall()
    relations = conn.execute(
        f"SELECT source_id, target_id, relation_type FROM relations WHERE {clause}",
        _ISOLATION_PARAMS,
    ).fetchall()
    return build_cloud(
        [(r[0], r[1], r[2]) for r in entities],
        [(r[0], r[1], r[2]) for r in relations],
    )


def build_cloud(
    entities: list[tuple[str, str, str]], relations: list[tuple[str, str, str]]
) -> Cloud:
    ids = [e[0] for e in entities]
    index = {entity_id: i for i, entity_id in enumerate(ids)}
    links: list[list[tuple[int, str, bool]]] = [[] for _ in ids]
    edge_count = 0
    for source, target, rel_type in relations:
        s, t = index.get(source), index.get(target)
        if s is None or t is None or s == t:  # endpoint hidden or missing
            continue
        links[s].append((t, rel_type, True))
        links[t].append((s, rel_type, False))
        edge_count += 1

    types = [e[1] for e in entities]
    counts: dict[str, int] = {}
    for t in types:
        counts[t] = counts.get(t, 0) + 1
    order = sorted(counts, key=lambda t: (-counts[t], t))
    cloud = Cloud(
        ids=ids,
        names=[e[2] for e in entities],
        types=types,
        links=links,
        edge_count=edge_count,
        type_order=order,
        type_counts=counts,
        colors={t: PALETTE[k % len(PALETTE)] for k, t in enumerate(order)},
        by_degree=sorted(range(len(ids)), key=lambda i: -len(links[i])),
    )
    _layout(cloud)
    return cloud


def _layout(cloud: Cloud) -> None:
    """Largest type at the core, the rest orbiting it; linked nodes pulled together.

    Positions derive from a hash of the entity id, so a node keeps its place
    across runs while the graph around it changes.
    """
    order = cloud.type_order
    if not order:
        return
    biggest = cloud.type_counts[order[0]]
    radii = {
        t: max(0.07, CORE_RADIUS * (cloud.type_counts[t] / biggest) ** (1 / 3)) for t in order
    }
    anchors = {order[0]: (0.0, 0.0, 0.0)}
    n = len(order) - 1
    golden = math.pi * (3 - math.sqrt(5))
    for k, t in enumerate(order[1:]):
        y = 1 - 2 * (k + 0.5) / n
        r = math.sqrt(1 - y * y)
        anchors[t] = (math.cos(k * golden) * r * ORBIT, y * ORBIT, math.sin(k * golden) * r * ORBIT)

    pos = []
    for entity_id, t in zip(cloud.ids, cloud.types):
        rng = random.Random(zlib.crc32(entity_id.encode("utf-8")))
        dx, dy, dz = rng.gauss(0, 1), rng.gauss(0, 1), rng.gauss(0, 1)
        scale = radii[t] * rng.random() ** 0.7 / (math.sqrt(dx * dx + dy * dy + dz * dz) or 1.0)
        ax, ay, az = anchors[t]
        pos.append((ax + dx * scale, ay + dy * scale, az + dz * scale))

    for _ in range(SMOOTH_PASSES):
        moved = []
        for i, (x, y, z) in enumerate(pos):
            nb = cloud.links[i]
            if not nb:
                moved.append((x, y, z))
                continue
            inv = 1.0 / len(nb)
            mx = sum(pos[j][0] for j, _, _ in nb) * inv
            my = sum(pos[j][1] for j, _, _ in nb) * inv
            mz = sum(pos[j][2] for j, _, _ in nb) * inv
            x += SMOOTH_ALPHA * (mx - x)
            y += SMOOTH_ALPHA * (my - y)
            z += SMOOTH_ALPHA * (mz - z)
            # Stay inside the own type's cluster so types remain readable.
            ax, ay, az = anchors[cloud.types[i]]
            limit = 1.5 * radii[cloud.types[i]]
            dist = math.sqrt((x - ax) ** 2 + (y - ay) ** 2 + (z - az) ** 2)
            if dist > limit:
                k = limit / dist
                x, y, z = ax + (x - ax) * k, ay + (y - ay) * k, az + (z - az) * k
            moved.append((x, y, z))
        pos = moved

    cloud.positions = pos
    cloud.anchors = anchors
    cloud.radius = max((math.sqrt(x * x + y * y + z * z) for x, y, z in pos), default=1.0) or 1.0


def _projector(cam: Camera, cloud: Cloud, gw: int, gh: int):
    cy, sy = math.cos(cam.yaw), math.sin(cam.yaw)
    cp, sp = math.cos(cam.pitch), math.sin(cam.pitch)
    radius = cloud.radius
    distance = 3.0 * radius
    scale = 0.45 * min(gw, gh) * cam.zoom / radius * (distance - radius) / distance
    half_w, half_h = gw / 2, gh / 2

    def project(x: float, y: float, z: float) -> tuple[int, int, float]:
        x, z = x * cy + z * sy, z * cy - x * sy
        y, z = y * cp - z * sp, y * sp + z * cp
        f = scale * distance / (distance - z)
        return int(half_w + x * f), int(half_h - y * f), z / radius

    return project


def _blur(values: list[float], width: int, height: int) -> list[float]:
    """Box blur, 5 cells wide and 3 tall (cells are about twice as tall as wide)."""
    rows = []
    for r in range(height):
        prefix = list(accumulate(values[r * width:(r + 1) * width], initial=0.0))
        rows.append([prefix[min(c + 3, width)] - prefix[max(c - 2, 0)] for c in range(width)])
    out: list[float] = []
    zero = [0.0] * width
    for r in range(height):
        above = rows[r - 1] if r else zero
        below = rows[r + 1] if r + 1 < height else zero
        out.extend(a + b + c for a, b, c in zip(above, rows[r], below))
    return out


def _cell_width(ch: str) -> int:
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


def render(
    cloud: Cloud,
    cam: Camera,
    width: int,
    height: int,
    *,
    focus_type: str | None = None,
    selected: int | None = None,
    hub_labels: int = 8,
) -> Frame:
    """Draw *cloud* into a ``width`` x ``height`` cell frame."""
    gw, gh = width * 2, height * 4
    n = width * height
    bits = [0] * n
    red, green, blue = [0.0] * n, [0.0] * n, [0.0] * n
    hits = [0] * n
    project = _projector(cam, cloud, gw, gh)
    # While a node is selected only it and its neighbours stay lit.
    lit = None if selected is None else {selected, *(j for j, _, _ in cloud.links[selected])}
    proj = []
    for i, (x, y, z) in enumerate(cloud.positions):
        u, v, depth = project(x, y, z)
        proj.append((u, v, depth))
        if not (0 <= u < gw and 0 <= v < gh):
            continue
        cell = (v >> 2) * width + (u >> 1)
        bits[cell] |= _DOT_BITS[v & 3][u & 1]
        t = cloud.types[i]
        bright = 0.4 + 0.3 * (depth + 1)  # nearer points are brighter
        if (focus_type is not None and t != focus_type) or (lit is not None and i not in lit):
            bright *= DIM
        r, g, b = cloud.colors[t]
        red[cell] += r * bright
        green[cell] += g * bright
        blue[cell] += b * bright
        hits[cell] += 1

    glow = [_blur(ch, width, height) for ch in (red, green, blue)]
    chars = [chr(0x2800 + b) if b else " " for b in bits]
    fg: list[RGB | None] = [None] * n
    bg: list[RGB | None] = [None] * n
    for cell in range(n):
        count = hits[cell]
        if count:
            boost = min(1.6, 1 + 0.15 * (count - 1)) / count
            fg[cell] = (
                min(255, int(red[cell] * boost)) & 0xF8,
                min(255, int(green[cell] * boost)) & 0xF8,
                min(255, int(blue[cell] * boost)) & 0xF8,
            )
    # Soft saturation: sparse areas stay dark, dense cores glow without a flat plateau.
    glow_r, glow_g, glow_b = (
        [int(GLOW_MAX * v / (v + GLOW_KNEE)) & 0xF8 for v in ch] for ch in glow
    )
    for cell, rgb in enumerate(zip(glow_r, glow_g, glow_b)):
        if rgb[0] or rgb[1] or rgb[2]:
            bg[cell] = rgb

    occupied = [False] * n

    def put_label(u: int, v: int, text: str, color: RGB, force: bool = False) -> None:
        row, col = v >> 2, (u >> 1) + 2
        if not 0 <= row < height or not 0 <= col < width:
            return
        cells: list[str] = []
        for ch in text:
            w = _cell_width(ch)
            if col + len(cells) + w > width:
                break
            cells.append(ch)
            if w == 2:
                cells.append("")  # continuation cell of a wide glyph
        start = row * width + col
        span = range(start, start + len(cells))
        if not cells or (not force and any(occupied[c] for c in span)):
            return
        for c, ch in zip(span, cells):
            chars[c], fg[c], occupied[c] = ch, color, True

    if selected is not None:
        su, sv, _ = proj[selected]
        for j, _, _ in cloud.links[selected][:MAX_EDGES_DRAWN]:
            _draw_line(su, sv, proj[j][0], proj[j][1], gw, gh, width, bits, chars, fg)
        if 0 <= su < gw and 0 <= sv < gh:
            cell = (sv >> 2) * width + (su >> 1)
            chars[cell], fg[cell] = "\u28ff", SELECTED_COLOR
        put_label(su, sv, cloud.names[selected][:40], SELECTED_COLOR, force=True)

    for t in cloud.type_order:
        u, v, _ = project(*cloud.anchors[t])
        put_label(u - 4, v, t, cloud.colors[t])

    shown = 0
    for i in cloud.by_degree:
        if shown == hub_labels or not cloud.degree(i):
            break
        if (focus_type is None or cloud.types[i] == focus_type) and (lit is None or i in lit):
            put_label(proj[i][0], proj[i][1], cloud.names[i][:24], HUB_LABEL_COLOR)
            shown += 1

    rows: list[list[Run]] = []
    for r in range(height):
        runs: list[Run] = []
        text: list[str] = []
        style: tuple[RGB | None, RGB | None] | None = None
        for cell in range(r * width, (r + 1) * width):
            cell_style = (fg[cell] if chars[cell] != " " else None, bg[cell])
            if cell_style != style and text:
                runs.append(("".join(text), *style))
                text = []
            style = cell_style
            text.append(chars[cell])
        if text:
            runs.append(("".join(text), *style))
        rows.append(runs)
    return Frame(rows=rows, proj=proj, width=width, height=height)


def _draw_line(u0, v0, u1, v1, gw, gh, width, bits, chars, fg) -> None:
    """Bresenham line in dot space; only dots inside the frame are drawn."""
    du, dv = abs(u1 - u0), -abs(v1 - v0)
    su, sv = (1 if u0 < u1 else -1), (1 if v0 < v1 else -1)
    err = du + dv
    for _ in range(gw + gh):  # bounded even for far off-screen endpoints
        if 0 <= u0 < gw and 0 <= v0 < gh:
            cell = (v0 >> 2) * width + (u0 >> 1)
            bits[cell] |= _DOT_BITS[v0 & 3][u0 & 1]
            chars[cell], fg[cell] = chr(0x2800 + bits[cell]), EDGE_COLOR
        if u0 == u1 and v0 == v1:
            return
        e2 = 2 * err
        if e2 >= dv:
            err += dv
            u0 += su
        if e2 <= du:
            err += du
            v0 += sv


def pick(
    cloud: Cloud, frame: Frame, col: int, row: int, focus_type: str | None = None
) -> int | None:
    """Node drawn nearest to cell (*col*, *row*), within two cells.

    Points in the clicked cell itself are ranked busiest first, then nearest to
    the camera, so a click on a dense cell lands on its hub.
    """
    best, best_key = None, None
    for i, (u, v, depth) in enumerate(frame.proj):
        if focus_type is not None and cloud.types[i] != focus_type:
            continue
        dc, dr = u / 2 - col - 0.5, (v / 4 - row - 0.5) * 2  # rows are ~2x taller
        d2 = dc * dc + dr * dr
        if d2 > 4:
            continue
        in_cell = (u >> 1) == col and (v >> 2) == row
        key = (0.0 if in_cell else 1.0 + d2, -cloud.degree(i), -depth)
        if best_key is None or key < best_key:
            best, best_key = i, key
    return best


def search(cloud: Cloud, query: str, focus_type: str | None = None) -> list[int]:
    """Entities whose name matches *query*: exact, then prefix, then substring; busiest first.

    A blank query matches every entity. *focus_type* keeps only that type.
    """
    q = query.strip().casefold()
    if not q:
        return [i for i in cloud.by_degree if focus_type is None or cloud.types[i] == focus_type]
    ranked = []
    for i, name in enumerate(cloud.names):
        if focus_type is not None and cloud.types[i] != focus_type:
            continue
        folded = name.casefold()
        if q in folded:
            tier = 0 if folded == q else 1 if folded.startswith(q) else 2
        elif cloud.ids[i] in cloud.step_details and (
            q in cloud.step_details[cloud.ids[i]].casefold() or q in cloud.types[i].casefold()
        ):
            tier = 3
        else:
            continue
        ranked.append((tier, -cloud.degree(i), folded, i))
    ranked.sort()
    return [i for *_, i in ranked]
