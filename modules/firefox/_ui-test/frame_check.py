"""Checks a screenshot of the browser window against its frame layout.

The image is an H x W x 3 uint8 array; rects are (left, top, right, bottom)
in image pixels, right and bottom exclusive. Every check returns a list of
failure strings naming the check, the coordinates and the colours.

Tolerances:
- COLOUR_TOLERANCE: solid fills come out of WebRender exact, but colours
  given as color-mix() or with alpha are rounded on the way, by a unit or
  two per channel. Anything further off is another colour.
- Antialiasing needs no tolerance outside the element rects: a rounded
  corner's blended pixels stay inside its element's border box, so rects
  are only rounded outwards to whole pixels.
- Corners are probed on the diagonal at the deepest pixel that lies
  wholly outside the rounded edge (corner_probe_inset), so antialiasing
  cannot reach it, and a square corner would show its border or fill
  there instead of the base colour.
"""

import itertools
import math

import numpy as np

COLOUR_TOLERANCE = 3
# Wider than a 1px border, which is not a gap.
MIN_GAP = 3
# How far apart the gaps may be: a rect edge on a fractional pixel rounds
# either way.
GAP_TOLERANCE = 1
# How far, as a distance in RGB, a pixel of a corner's antialiased band may
# lie from every blend of the colours meeting there. Clean blends are off by
# rounding, Firefox's sidebar a little more: its border and panel are
# antialiased separately. A clip that lets a white canvas through the edge
# adds up to a quarter of the distance from white to the base, about 80 on
# a dark base.
BAND_TOLERANCE = 20
# Radii below this cannot be told from a square corner by a probe pixel.
MIN_RADIUS = 4
# Mismatching pixels listed per failure; the rest are summarised.
SAMPLES = 5


def hexcolour(c):
    return "#{:02x}{:02x}{:02x}".format(*(int(v) for v in c[:3]))


def close(a, b, tolerance=COLOUR_TOLERANCE):
    return int(np.max(np.abs(np.asarray(a[:3], dtype=int) - np.asarray(b[:3], dtype=int)))) <= tolerance


def outward(rect):
    """The rect rounded outwards to whole pixels."""
    left, top, right, bottom = rect
    return (math.floor(left), math.floor(top), math.ceil(right), math.ceil(bottom))


def dominant_colour(img, rect, exclude=()):
    """The most common colour in rect outside the excluded rects."""
    left, top, right, bottom = outward(rect)
    mask = np.zeros(img.shape[:2], dtype=bool)
    mask[max(top, 0) : bottom, max(left, 0) : right] = True
    for r in exclude:
        el, et, er, eb = outward(r)
        mask[max(et, 0) : eb, max(el, 0) : er] = False
    pixels = img[mask][:, :3]
    if len(pixels) == 0:
        raise ValueError(f"no pixels in {rect} outside {list(exclude)}")
    colours, counts = np.unique(pixels, axis=0, return_counts=True)
    return tuple(int(v) for v in colours[np.argmax(counts)])


def check_plain_background(img, area, base, holes):
    """Every pixel of area outside the holes is the base colour."""
    left, top, right, bottom = outward(area)
    mask = np.zeros(img.shape[:2], dtype=bool)
    mask[top:bottom, left:right] = True
    for r in holes:
        hl, ht, hr, hb = outward(r)
        mask[max(ht, 0) : hb, max(hl, 0) : hr] = False
    diff = np.max(np.abs(img[:, :, :3].astype(int) - np.asarray(base, dtype=int)), axis=2)
    bad = mask & (diff > COLOUR_TOLERANCE)
    ys, xs = np.nonzero(bad)
    if len(xs) == 0:
        return []
    colours, counts = np.unique(img[ys, xs][:, :3], axis=0, return_counts=True)
    common = ", ".join(f"{hexcolour(c)} x{n}" for c, n in sorted(zip(colours, counts), key=lambda p: -p[1])[:3])
    samples = ", ".join(f"({x},{y}) {hexcolour(img[y, x])}" for y, x in list(zip(ys, xs))[:SAMPLES])
    return [
        f"background: {len(xs)} pixels are not the base colour {hexcolour(base)}, "
        f"within x {xs.min()}..{xs.max()}, y {ys.min()}..{ys.max()}; "
        f"colours {common}; first {samples}"
    ]


def base_run(img, base, x, y, dx, dy, limit):
    """How many pixels from (x, y), stepping by (dx, dy), are the base
    colour before the first that is not, at most limit."""
    n = 0
    while n < limit:
        px, py = x + dx * n, y + dy * n
        if not (0 <= px < img.shape[1] and 0 <= py < img.shape[0]) or not close(img[py, px], base):
            break
        n += 1
    return n


def measure_gaps(img, base, top, page, sidebar=None, launcher=None):
    """The gaps around and between the panels, in pixels, as base-colour
    runs through the middle of each panel: from the window edge (or the
    launcher's right edge) to the first panel, from the page to the right
    and bottom edges, from the toolbars (top) down to each panel, and from
    the sidebar to the page. The rects say where the panels are; only the
    runs count, as they are what the eye sees."""
    height, width = img.shape[:2]
    limit = max(width, height)
    page = outward(page)
    first = outward(sidebar) if sidebar else page
    start = math.ceil(launcher[2]) if launcher else 0
    gaps = {
        "left": base_run(img, base, start, (first[1] + first[3]) // 2, 1, 0, limit),
        "right": base_run(img, base, width - 1, (page[1] + page[3]) // 2, -1, 0, limit),
        "bottom": base_run(img, base, (page[0] + page[2]) // 2, height - 1, 0, -1, limit),
        "top": base_run(img, base, (page[0] + page[2]) // 2, math.ceil(top), 0, 1, limit),
    }
    if sidebar:
        sidebar = outward(sidebar)
        mid_x, mid_y = (sidebar[0] + sidebar[2]) // 2, (sidebar[1] + sidebar[3]) // 2
        gaps["sidebar bottom"] = base_run(img, base, mid_x, height - 1, 0, -1, limit)
        gaps["sidebar top"] = base_run(img, base, mid_x, math.ceil(top), 0, 1, limit)
        # From the sidebar's last pixel on its middle row to the page.
        edge = sidebar[2] - 1
        while edge > sidebar[0] and close(img[mid_y, edge], base):
            edge -= 1
        gaps["between"] = base_run(img, base, edge + 1, mid_y, 1, 0, limit)
    return gaps


def check_gaps(gaps):
    """Every gap is within GAP_TOLERANCE of the right gap, which is always
    the page's distance from the window edge, and that is at least MIN_GAP.
    The sidebar's top is level with the page's."""
    failures = []
    want = gaps["right"]
    if want < MIN_GAP:
        failures.append(f"gap: right gap is {want}px, want at least {MIN_GAP}px")
    for name, gap in gaps.items():
        if abs(gap - want) > GAP_TOLERANCE:
            failures.append(f"gap: {name} gap is {gap}px, want the right gap's {want}px")
    if "sidebar top" in gaps and abs(gaps["sidebar top"] - gaps["top"]) > GAP_TOLERANCE:
        failures.append(
            f"align: sidebar top is {gaps['sidebar top']}px below the toolbars, the page's {gaps['top']}px"
        )
    return failures


def corner_probe_inset(radius):
    """The deepest diagonal step from a corner whose pixel lies wholly
    outside a rounded edge of this radius: the pixel's centre is at least
    half a pixel diagonal (0.71) beyond the arc."""
    return math.floor(radius - 0.5 - (radius + 0.71) / math.sqrt(2))


CORNERS = ("top-left", "top-right", "bottom-right", "bottom-left")


def corner_points(rect, corner, radius):
    """(probe, inward): the probe pixel just outside the rounded edge and
    the pixel one radius inwards on the corner's diagonal."""
    left, top, right, bottom = outward(rect)
    k = corner_probe_inset(radius)
    r = math.ceil(radius)
    xs = {"left": (left, 1), "right": (right - 1, -1)}
    ys = {"top": (top, 1), "bottom": (bottom - 1, -1)}
    vertical, horizontal = corner.split("-")
    (x, dx), (y, dy) = xs[horizontal], ys[vertical]
    return (x + dx * k, y + dy * k), (x + dx * r, y + dy * r)


def check_corners(img, name, rect, radii, base, fills):
    """Each corner of rect is rounded: the probe pixel outside the rounded
    edge is the base colour and the pixel one radius inwards is the fill.
    radii and fills are by corner; a fill of None only needs the inward
    pixel to differ from the base colour."""
    failures = []
    for corner in CORNERS:
        radius = radii[corner]
        if radius < MIN_RADIUS:
            failures.append(f"corner: {name} {corner}: radius {radius:g}px, want at least {MIN_RADIUS}px")
            continue
        (px, py), (ix, iy) = corner_points(rect, corner, radius)
        probe, inward = img[py, px], img[iy, ix]
        if not close(probe, base):
            failures.append(
                f"corner: {name} {corner} not rounded: ({px},{py}) is {hexcolour(probe)}, "
                f"want base {hexcolour(base)}"
            )
        fill = fills[corner]
        if fill is None:
            if close(inward, base):
                failures.append(
                    f"corner: {name} {corner}: ({ix},{iy}) is the base colour {hexcolour(base)}, want the fill"
                )
        elif not close(inward, fill):
            failures.append(
                f"corner: {name} {corner}: ({ix},{iy}) is {hexcolour(inward)}, want fill {hexcolour(fill)}"
            )
        failures += check_band(img, name, rect, corner, radius, base)
    return failures


def hull_distance(pixels, colours):
    """The distance of each pixel (N x 3) from the convex hull of the
    colours: how far it is from every blend of them. The nearest blend lies
    inside the hull of some subset of them, found by least squares."""
    pixels = np.asarray(pixels, dtype=float)
    colours = np.unique(np.asarray(colours, dtype=float), axis=0)
    best = np.full(len(pixels), np.inf)
    for size in range(1, len(colours) + 1):
        for subset in itertools.combinations(colours, size):
            origin, rest = subset[0], np.array(subset[1:]).reshape(-1, 3)
            if len(rest):
                axes = (rest - origin).T
                t = np.linalg.lstsq(axes, (pixels - origin).T, rcond=None)[0]
                inside = (t >= -1e-9).all(axis=0) & (t.sum(axis=0) <= 1 + 1e-9)
                nearest = origin + (axes @ t).T
            else:
                inside = np.ones(len(pixels), dtype=bool)
                nearest = np.broadcast_to(origin, pixels.shape)
            dist = np.linalg.norm(pixels - nearest, axis=1)
            best = np.where(inside, np.minimum(best, dist), best)
    return best


def check_band(img, name, rect, corner, radius, base):
    """Every pixel of the square between a corner's probe and inward pixels
    is a blend of the base, the fill (the inward pixel) and the colours of
    the two edges past the arc (a border, or the fill again)."""
    (px, py), (ix, iy) = corner_points(rect, corner, radius)
    x0, x1 = sorted((px, ix))
    y0, y1 = sorted((py, iy))
    left, top, right, bottom = outward(rect)
    side_x = left if corner.endswith("left") else right - 1
    side_y = top if corner.startswith("top") else bottom - 1
    base = np.asarray(base[:3])
    fill = img[iy, ix][:3]
    # The edges one radius along from the corner, where they are straight.
    edges = [img[iy, side_x][:3], img[side_y, ix][:3]]
    band = img[y0 : y1 + 1, x0 : x1 + 1, :3].reshape(-1, 3)
    dist = hull_distance(band, [base, fill, *edges])
    bad = np.nonzero(dist > BAND_TOLERANCE)[0]
    if len(bad) == 0:
        return []
    width = x1 - x0 + 1
    worst = bad[np.argmax(dist[bad])]

    def at(i):
        return f"({x0 + i % width},{y0 + i // width}) {hexcolour(band[i])} off by {dist[i]:.0f}"

    edge_list = "/".join(hexcolour(e) for e in edges)
    return [
        f"band: {name} {corner}: {len(bad)} pixels are no blend of base {hexcolour(base)}, "
        f"fill {hexcolour(fill)} and edges {edge_list}; worst {at(worst)}; "
        f"first {', '.join(at(i) for i in bad[:SAMPLES])}"
    ]


def check_fill(img, name, rect, fill):
    """The centre of rect shows the fixture's colour."""
    left, top, right, bottom = outward(rect)
    x, y = (left + right) // 2, (top + bottom) // 2
    if not close(img[y, x], fill):
        return [f"fill: {name} centre ({x},{y}) is {hexcolour(img[y, x])}, want {hexcolour(fill)}"]
    return []


def scaled(rect, scale):
    return tuple(v * scale for v in rect)


def check_window(img, layout, page_colour, sidebar_colour):
    """Every check on one screenshot, given the chrome layout in CSS pixels
    (see ui_test.py's LAYOUT_SCRIPT). Returns (base colour, gaps, failures)."""
    s = layout["scale"]
    height, width = img.shape[:2]
    toolbox = scaled(layout["toolbox"], s)
    base = dominant_colour(img, scaled(layout["navbar"], s), [scaled(r, s) for r in layout["navbarItems"]])
    page = layout["page"]
    sidebar = layout["sidebar"]
    launcher = layout["launcher"]

    holes = [scaled(page["rect"], s)]
    if sidebar:
        holes.append(scaled(sidebar["rect"], s))
    if launcher:
        holes += [scaled(r, s) for r in launcher["buttons"]]

    failures = check_plain_background(img, (0, toolbox[3], width, height), base, holes)
    gaps = measure_gaps(
        img,
        base,
        toolbox[3],
        scaled(page["rect"], s),
        scaled(sidebar["rect"], s) if sidebar else None,
        scaled(launcher["rect"], s) if launcher else None,
    )
    failures += check_gaps(gaps)
    failures += check_fill(img, "page", scaled(page["rect"], s), page_colour)
    failures += check_corners(
        img,
        "page",
        scaled(page["rect"], s),
        {c: page["radii"][c] * s for c in CORNERS},
        base,
        dict.fromkeys(CORNERS, page_colour),
    )
    if sidebar:
        panel = scaled(sidebar["panel"], s)
        failures += check_fill(img, "sidebar", panel, sidebar_colour)
        radii = {c: sidebar["radii"][c] * s for c in CORNERS}
        fills = {}
        for corner in CORNERS:
            _, (x, y) = corner_points(scaled(sidebar["rect"], s), corner, radii[corner])
            left, top, right, bottom = outward(panel)
            # Firefox's panel header, where shown, covers the top corners.
            fills[corner] = sidebar_colour if left <= x < right and top <= y < bottom else None
        failures += check_corners(img, "sidebar", scaled(sidebar["rect"], s), radii, base, fills)
    return base, gaps, failures
