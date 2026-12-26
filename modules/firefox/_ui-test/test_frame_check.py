import unittest

import numpy as np

import frame_check

BASE = (0x44, 0x43, 0x4B)
PAGE = (0xE0, 0xA0, 0x30)
SIDEBAR = (0x30, 0x70, 0xC0)
URLBAR = (0x20, 0x20, 0x20)
W, H, TOOLBAR, GAP = 300, 200, 40, 6


def rounded(img, rect, radius, colour):
    """Fills rect with colour, leaving out what lies beyond radius at the
    corners (by pixel centre: no antialiasing)."""
    left, top, right, bottom = rect
    ys, xs = np.mgrid[top:bottom, left:right] + 0.5
    cx = np.clip(xs, left + radius, right - radius)
    cy = np.clip(ys, top + radius, bottom - radius)
    inside = (xs - cx) ** 2 + (ys - cy) ** 2 <= radius**2
    img[top:bottom, left:right][inside] = colour


def coverage(rect, radius, samples=4):
    """How much of each pixel of rect lies inside its rounded edge, by
    samples x samples points per pixel."""
    left, top, right, bottom = rect
    offsets = (np.arange(samples) + 0.5) / samples
    ys, xs = np.mgrid[top:bottom, left:right]
    inside = np.zeros(ys.shape)
    for oy in offsets:
        for ox in offsets:
            x, y = xs + ox, ys + oy
            cx = np.clip(x, left + radius, right - radius)
            cy = np.clip(y, top + radius, bottom - radius)
            inside += (x - cx) ** 2 + (y - cy) ** 2 <= radius**2
    return inside[..., None] / samples**2


def antialiased(img, rect, radius, colour):
    """Paints colour over rect, blending its rounded edge by coverage."""
    left, top, right, bottom = rect
    a = coverage(rect, radius)
    area = img[top:bottom, left:right].astype(float)
    img[top:bottom, left:right] = np.rint(a * np.asarray(colour) + (1 - a) * area)


def window(sidebar=True, page_radius=10, sidebar_radius=12, sidebar_top=TOOLBAR + GAP, right_gap=GAP):
    img = np.zeros((H, W, 3), dtype=np.uint8)
    img[:] = BASE
    urlbar = (100, 8, 200, 32)
    img[urlbar[1] : urlbar[3], urlbar[0] : urlbar[2]] = URLBAR
    bottom = H - GAP
    sidebar_rect = (GAP, sidebar_top, GAP + 80, bottom) if sidebar else None
    page_left = (sidebar_rect[2] + GAP) if sidebar else GAP
    page_rect = (page_left, TOOLBAR + GAP, W - right_gap, bottom)
    corners = dict.fromkeys(frame_check.CORNERS, page_radius)
    if page_radius:
        rounded(img, page_rect, page_radius, PAGE)
    else:
        img[page_rect[1] : page_rect[3], page_rect[0] : page_rect[2]] = PAGE
    layout = {
        "scale": 1,
        "toolbox": [0, 0, W, TOOLBAR],
        "navbar": [0, 0, W, TOOLBAR],
        "navbarItems": [list(urlbar)],
        "page": {"rect": list(page_rect), "radii": corners},
        "sidebar": None,
        "launcher": None,
    }
    if sidebar:
        rounded(img, sidebar_rect, sidebar_radius, SIDEBAR)
        layout["sidebar"] = {
            "rect": list(sidebar_rect),
            "radii": dict.fromkeys(frame_check.CORNERS, sidebar_radius),
            "panel": list(sidebar_rect),
            "header": None,
        }
    return img, layout


def check(img, layout):
    return frame_check.check_window(img, layout, PAGE, SIDEBAR)


class CheckWindowTest(unittest.TestCase):
    def test_clean_window_passes(self):
        for sidebar in (True, False):
            base, gaps, failures = check(*window(sidebar=sidebar))
            self.assertEqual(base, BASE)
            self.assertEqual(failures, [])
            self.assertEqual(set(gaps.values()), {GAP})

    def test_base_colour_comes_from_the_toolbar(self):
        img, layout = window()
        other = (0x70, 0x20, 0x20)
        img[(img == BASE).all(axis=2)] = other
        base, _, failures = frame_check.check_window(img, layout, PAGE, SIDEBAR)
        self.assertEqual(base, other)
        self.assertEqual(failures, [])

    def test_darker_strip_is_reported_with_its_place(self):
        img, layout = window(sidebar=False)
        img[H - 3 : H - 1, 20:60] = (0x2B, 0x2A, 0x33)
        _, _, failures = check(img, layout)
        (strip,) = [f for f in failures if f.startswith("background:")]
        self.assertIn("80 pixels", strip)
        self.assertIn("x 20..59, y 197..198", strip)
        self.assertIn("#2b2a33", strip)

    def test_square_corner_fails(self):
        _, _, failures = check(*window(sidebar=False, page_radius=0))
        self.assertTrue(any("radius 0px" in f for f in failures), failures)

        img, layout = window(sidebar=False, page_radius=0)
        layout["page"]["radii"] = dict.fromkeys(frame_check.CORNERS, 10)
        _, _, failures = check(img, layout)
        corners = [f for f in failures if "not rounded" in f]
        self.assertEqual(len(corners), 4, failures)
        self.assertIn("page top-left not rounded: (7,47) is #e0a030", corners[0])

    def test_unequal_gap_is_named_with_its_value(self):
        _, gaps, failures = check(*window(right_gap=10))
        self.assertEqual(gaps["right"], 10)
        self.assertIn("gap: left gap is 6px, want the right gap's 10px", failures)

    def test_gap_within_a_pixel_passes(self):
        _, _, failures = check(*window(right_gap=GAP + 1))
        self.assertEqual(failures, [])

    def test_sidebar_below_the_page_fails(self):
        _, gaps, failures = check(*window(sidebar_top=TOOLBAR + GAP + 3))
        self.assertEqual(gaps["sidebar top"], GAP + 3)
        self.assertIn("align: sidebar top is 9px below the toolbars, the page's 6px", failures)

    def test_launcher_buttons_and_left_gap(self):
        img, layout = window(sidebar=False)
        # A launcher strip with a button, then the page a gap from it.
        launcher = (0, TOOLBAR, 30, H)
        page = layout["page"]["rect"]
        img[page[1] : page[3], page[0] : page[2]] = BASE
        page = [30 + GAP, page[1], page[2], page[3]]
        rounded(img, tuple(page), 10, PAGE)
        img[60:70, 10:20] = (0xFF, 0xFF, 0xFF)
        layout["page"]["rect"] = page
        layout["launcher"] = {"rect": list(launcher), "buttons": [[10, 60, 20, 70]]}
        _, gaps, failures = check(img, layout)
        self.assertEqual(failures, [])
        self.assertEqual(gaps["left"], GAP)


class BandTest(unittest.TestCase):
    RECT = (GAP, TOOLBAR + GAP, W - GAP, H - GAP)

    def page(self, *layers):
        img, layout = window(sidebar=False)
        img[TOOLBAR:, :] = BASE
        for colour in layers:
            antialiased(img, self.RECT, 10, colour)
        return img, layout

    def test_antialiased_corners_pass(self):
        _, _, failures = check(*self.page(PAGE))
        self.assertEqual(failures, [])

    def test_white_under_the_fill_fails_at_every_corner(self):
        # The page's white canvas and its fill, each clipped to the corner.
        img, layout = self.page((0xFF, 0xFF, 0xFF), PAGE)
        _, _, failures = check(img, layout)
        bands = [f for f in failures if f.startswith("band:")]
        self.assertEqual([f.split(":")[1] for f in bands], [f" page {c}" for c in frame_check.CORNERS])
        self.assertIn("no blend of base #44434b, fill #e0a030 and edges #e0a030/#e0a030", bands[0])
        worst = bands[0].split("worst ")[1].split(";")[0]
        x, y = (int(v) for v in worst[1 : worst.index(")")].split(","))
        self.assertEqual(worst.split()[1], frame_check.hexcolour(img[y, x]))
        self.assertGreater(int(worst.split("off by ")[1]), 50)

    def test_border_around_the_fill_passes(self):
        # A border ring under the fill: three colours meet on the edge.
        img, layout = window(sidebar=False)
        img[TOOLBAR:, :] = BASE
        antialiased(img, self.RECT, 10, (0x37, 0x36, 0x3F))
        left, top, right, bottom = self.RECT
        antialiased(img, (left + 1, top + 1, right - 1, bottom - 1), 9, PAGE)
        _, _, failures = check(img, layout)
        self.assertEqual(failures, [])


class HullDistanceTest(unittest.TestCase):
    def test_distances(self):
        black, white, red = (0, 0, 0), (255, 255, 255), (255, 0, 0)
        pixels = [(128, 128, 128), (200, 50, 50), (255, 0, 100)]
        d = frame_check.hull_distance(pixels, [black, white, red])
        self.assertAlmostEqual(d[0], 0, places=6)
        self.assertAlmostEqual(d[1], 0, places=6)
        self.assertGreater(d[2], 50)
        self.assertAlmostEqual(frame_check.hull_distance([(100, 0, 10)], [black, red])[0], 10, places=6)


class CornerProbeTest(unittest.TestCase):
    def test_probe_lies_outside_the_arc(self):
        for radius in range(4, 40):
            k = frame_check.corner_probe_inset(radius)
            self.assertGreaterEqual(k, 0, radius)
            centre = radius - k - 0.5
            self.assertGreaterEqual(centre * 2**0.5, radius + 0.7, radius)

    def test_known_radii(self):
        self.assertEqual(frame_check.corner_probe_inset(10), 1)
        self.assertEqual(frame_check.corner_probe_inset(12), 2)


if __name__ == "__main__":
    unittest.main()
