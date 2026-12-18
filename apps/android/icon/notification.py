#!/usr/bin/env python3
"""Writes the status bar's notification icon, res/drawable/ic_status_bar_logo.xml.

It is the logo of foreground.svg as one white shape, eyes cut out as the monochrome layer has them,
scaled so its width fills the 22dp live area of Android's 24dp notification icon. The planet hides
the ring behind it, so the ring is clipped to outside the planet and its front arc drawn again on
top. The gap where that arc passes in front of the planet is the foreground's mask: everything
within 2.8 units of the arc. A vector drawable can't stroke a clip, so the gap's edges, the arc
offset to each side, are traced here; a plain elliptical arc would be off by up to 0.6 units.

Run from this folder after changing the logo.
"""

import math
from pathlib import Path

ICON_DP = 24
LIVE_DP = 22
CENTRE = 16.0
RING_RX, RING_RY, RING_TILT, RING_STROKE = 12.6, 4.0, -18.0, 2.8
PLANET_R = 8.6
# The ring is clipped this far inside the planet's edge, so two soft edges don't leave a seam.
RING_UNDER_PLANET = 0.3
EYE_R, EYES, EYE_TILT = 1.5, ((13.0, 14.2), (19.0, 14.2)), -14.0
GAP_HALF_WIDTH = 2.8
# Half the gap's length along the ring, in the ring's own x: the planet ends at 8.6, and the
# ring curves too tightly for a 2.8 offset past about 12.
GAP_REACH = 11.0
SAMPLES = 64
# The logo's box, wound clockwise; a clip cuts holes in it with shapes wound the other way.
SQUARE = "M0,0 L32,0 L32,32 L0,32 Z"
OUTPUT = Path(__file__).resolve().parent.parent / "app/src/main/res/drawable/ic_status_bar_logo.xml"


def rotated(point, degrees):
    angle = math.radians(degrees)
    x, y = point[0] - CENTRE, point[1] - CENTRE
    return (
        CENTRE + x * math.cos(angle) - y * math.sin(angle),
        CENTRE + x * math.sin(angle) + y * math.cos(angle),
    )


def front_arc(t):
    """A point of the ring's front half (t from 0 to pi) and its outward unit normal, untilted."""
    point = (CENTRE + RING_RX * math.cos(t), CENTRE + RING_RY * math.sin(t))
    normal = (RING_RY * math.cos(t), RING_RX * math.sin(t))
    length = math.hypot(*normal)
    return point, (normal[0] / length, normal[1] / length)


def gap_outline():
    """The gap as a polygon, wound against SQUARE so it cuts a hole in it under either fill rule."""
    reach = math.acos(GAP_REACH / RING_RX)
    params = [reach + (math.pi - 2 * reach) * i / SAMPLES for i in range(SAMPLES + 1)]
    outer, inner = [], []
    for t in params:
        (x, y), (nx, ny) = front_arc(t)
        outer.append(rotated((x + GAP_HALF_WIDTH * nx, y + GAP_HALF_WIDTH * ny), RING_TILT))
        inner.append(rotated((x - GAP_HALF_WIDTH * nx, y - GAP_HALF_WIDTH * ny), RING_TILT))
    return (outer + inner[::-1])[::-1]


def number(value):
    text = f"{value:.3f}".rstrip("0").rstrip(".")
    return "0" if text == "-0" else text


def polygon(points):
    return "M" + " L".join(f"{number(x)},{number(y)}" for x, y in points) + " Z"


def circle(centre, radius):
    """Wound against SQUARE, like the gap."""
    x, y = centre
    r = number(radius)
    return (
        f"M{number(x - radius)},{number(y)} a{r},{r} 0 1,0 {number(2 * radius)},0 "
        f"a{r},{r} 0 1,0 {number(-2 * radius)},0 Z"
    )


def glyph_bounds():
    """The shape's bounds: the stroked ring's, widened by half its stroke, and the planet's."""
    half = RING_STROKE / 2
    xs, ys = [CENTRE - PLANET_R, CENTRE + PLANET_R], [CENTRE - PLANET_R, CENTRE + PLANET_R]
    for i in range(3600):
        t = 2 * math.pi * i / 3600
        x, y = rotated((CENTRE + RING_RX * math.cos(t), CENTRE + RING_RY * math.sin(t)), RING_TILT)
        xs += [x - half, x + half]
        ys += [y - half, y + half]
    return min(xs), min(ys), max(xs), max(ys)


def main():
    left, top, right, bottom = glyph_bounds()
    scale = LIVE_DP / (right - left)
    translate_x = (ICON_DP - (right - left) * scale) / 2 - left * scale
    translate_y = (ICON_DP - (bottom - top) * scale) / 2 - top * scale
    ring = (
        f"M{number(CENTRE - RING_RX)},{number(CENTRE)} a{number(RING_RX)},{number(RING_RY)} 0 1,0 "
        f"{number(2 * RING_RX)},0 a{number(RING_RX)},{number(RING_RY)} 0 1,0 {number(-2 * RING_RX)},0 Z"
    )
    front_arc_path = f"M{number(CENTRE - RING_RX)},{number(CENTRE)} a{number(RING_RX)},{number(RING_RY)} 0 0,0 {number(2 * RING_RX)},0"
    planet = " ".join([circle((CENTRE, CENTRE), PLANET_R)] + [circle(rotated(eye, EYE_TILT), EYE_R) for eye in EYES])
    OUTPUT.write_text(f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Generated from the logo by apps/android/icon/notification.py. Don't edit; run the script. -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="{ICON_DP}dp"
    android:height="{ICON_DP}dp"
    android:viewportWidth="{ICON_DP}"
    android:viewportHeight="{ICON_DP}">
    <group
        android:translateX="{number(translate_x)}"
        android:translateY="{number(translate_y)}"
        android:scaleX="{number(scale)}"
        android:scaleY="{number(scale)}">
        <group>
            <clip-path android:pathData="{SQUARE} {circle((CENTRE, CENTRE), PLANET_R - RING_UNDER_PLANET)}" />
            <group
                android:rotation="{number(RING_TILT)}"
                android:pivotX="{number(CENTRE)}"
                android:pivotY="{number(CENTRE)}">
                <path
                    android:pathData="{ring}"
                    android:strokeColor="#FFFFFFFF"
                    android:strokeWidth="{number(RING_STROKE)}" />
            </group>
        </group>
        <group
            android:rotation="{number(RING_TILT)}"
            android:pivotX="{number(CENTRE)}"
            android:pivotY="{number(CENTRE)}">
            <path
                android:pathData="{front_arc_path}"
                android:strokeColor="#FFFFFFFF"
                android:strokeLineCap="round"
                android:strokeWidth="{number(RING_STROKE)}" />
        </group>
        <group>
            <clip-path android:pathData="{SQUARE} {polygon(gap_outline())}" />
            <path
                android:fillColor="#FFFFFFFF"
                android:fillType="evenOdd"
                android:pathData="{planet}" />
        </group>
    </group>
</vector>
""")
    print(f"glyph {number((right - left) * scale)} x {number((bottom - top) * scale)} dp in a {ICON_DP} dp box")


if __name__ == "__main__":
    main()
