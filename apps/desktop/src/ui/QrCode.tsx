import { generate } from "lean-qr";
import { toSvgPath } from "lean-qr/extras/svg";
import { useMemo } from "react";

/** The white margin scanners expect, in squares. */
const QUIET_SQUARES = 4;
/** With fewer, cameras misread squares that crisp edges draw unevenly. */
const MIN_DEVICE_PIXELS_PER_SQUARE = 3;
const MIN_SIZE = 280;

/**
 * A QR code of `value`, black on white in both themes, for a phone to scan.
 * Every square takes the same whole number of device pixels, at least three,
 * and the code at least 280 px, until the window is too narrow or short.
 */
export function QrCode({ value, label }: { value: string; label: string }) {
  const { path, side } = useMemo(() => {
    const code = generate(value);
    return { path: toSvgPath(code), side: code.size + 2 * QUIET_SQUARES };
  }, [value]);
  const size = sizeFor(side, window.devicePixelRatio);
  return (
    <svg
      role="img"
      aria-label={label}
      width={size}
      height={size}
      viewBox={`${-QUIET_SQUARES} ${-QUIET_SQUARES} ${side} ${side}`}
      style={{ width: `min(100%, ${size}px, 50dvh)`, height: "auto" }}
      className="aspect-square rounded-lg bg-white text-black"
      shapeRendering="crispEdges"
    >
      <path d={path} fill="currentColor" />
    </svg>
  );
}

/** The size in CSS pixels that gives each of `side` squares a whole number of device pixels. */
function sizeFor(side: number, devicePixelRatio: number): number {
  const devicePixelsPerSquare = Math.max(MIN_DEVICE_PIXELS_PER_SQUARE, Math.ceil((MIN_SIZE * devicePixelRatio) / side));
  return (side * devicePixelsPerSquare) / devicePixelRatio;
}
