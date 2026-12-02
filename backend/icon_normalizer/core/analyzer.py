"""Alpha-channel geometry analysis, classification and dead-band planning.

Pure functions over PIL images / numpy arrays. Thresholds and the dead-band
formula are frozen: CORE_ALPHA=200 marks the meaningful core, FULL_ALPHA=8 the
outer shadow halo; the ±2 percentage-point dead band preserves in-tolerance
vendor artwork untouched.
"""
from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Any

import numpy as np
from PIL import Image

CORE_ALPHA = 200
FULL_ALPHA = 8

#: Exponent of the fitted ellipse silhouette test and IoU gates are kept here so
#: the classifier stays a single readable table.
CIRCLE_ASPECT_RANGE = (0.95, 1.05)
CIRCLE_IOU_MIN = 0.92
RECT_FILL_MIN = 0.86
RECT_RING_MIN = 0.75

CLASSES = ("plate-rect", "plate-rounded", "plate-circle", "artwork", "glyph")

#: A plate whose corners stay this opaque is considered square-cornered.
SHARP_CORNER_ALPHA = 0.5

#: Convex-hull fill baseline (a superellipse squircle occupies ~92.7% of its box).
SQUIRCLE_FILL_REF = 0.927
OPTICAL_FILL_MIN = 0.35


@dataclass(frozen=True)
class Classification:
    cls: str
    reason: str
    confidence: str  # 'high' | 'medium' | 'review' | 'reviewed' | 'user' | 'automatic'


def bbox_of(mask: np.ndarray) -> tuple[int, int, int, int] | None:
    ys, xs = np.where(mask)
    if not len(xs):
        return None
    return (int(xs.min()), int(ys.min()), int(xs.max() + 1), int(ys.max() + 1))


class AnalysisError(ValueError):
    """The artwork has no opaque core and cannot be measured."""


@dataclass(frozen=True)
class IconMetrics:
    """Measured geometry of one source image.

    ``as_dict``/``from_dict`` key sets are frozen: they are persisted inside
    ``manifest.json``'s analysis cache.
    """

    core_bbox: tuple[int, int, int, int]
    full_bbox: tuple[int, int, int, int]
    source_ratio: float
    strict_ratio: float | None
    width_ratio: float
    height_ratio: float
    fill: float
    ring: float
    ellipse_iou: float
    aspect: float
    cx: float
    cy: float
    core_alpha: int = CORE_ALPHA
    full_alpha: int = FULL_ALPHA
    #: Mean opacity at the four corners of the core box (1.0 = square corners).
    corner_alpha: float = 1.0
    #: Convex-hull visible fill fraction of the core box (1.0 = solid box).
    hull_fill: float | None = None

    def as_dict(self) -> dict[str, Any]:
        return {
            "core_bbox": list(self.core_bbox),
            "full_bbox": list(self.full_bbox),
            "source_ratio": self.source_ratio,
            "strict_ratio": self.strict_ratio,
            "width_ratio": self.width_ratio,
            "height_ratio": self.height_ratio,
            "fill": self.fill,
            "ring": self.ring,
            "ellipse_iou": self.ellipse_iou,
            "aspect": self.aspect,
            "cx": self.cx,
            "cy": self.cy,
            "core_alpha": self.core_alpha,
            "full_alpha": self.full_alpha,
            "corner_alpha": self.corner_alpha,
            "hull_fill": self.hull_fill,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "IconMetrics":
        raw_hull = data.get("hull_fill")
        return cls(
            core_bbox=tuple(data["core_bbox"]),
            full_bbox=tuple(data["full_bbox"]),
            source_ratio=float(data["source_ratio"]),
            strict_ratio=None if data.get("strict_ratio") is None else float(data["strict_ratio"]),
            width_ratio=float(data["width_ratio"]),
            height_ratio=float(data["height_ratio"]),
            fill=float(data["fill"]),
            ring=float(data["ring"]),
            ellipse_iou=float(data["ellipse_iou"]),
            aspect=float(data["aspect"]),
            cx=float(data["cx"]),
            cy=float(data["cy"]),
            core_alpha=int(data.get("core_alpha", CORE_ALPHA)),
            full_alpha=int(data.get("full_alpha", FULL_ALPHA)),
            corner_alpha=float(data.get("corner_alpha", 1.0)),
            hull_fill=None if raw_hull is None else float(raw_hull),
        )


def _convex_hull_fill(mask: np.ndarray) -> float:
    """Convex-hull area over the core bounding box using pixel-cell outer corners."""
    h, w = mask.shape
    row_has = np.flatnonzero(np.asarray(mask.any(axis=1), dtype=bool))
    if not row_has.size:
        return 0.0
    row_indices = [int(ry) for ry in row_has]
    left_idx: list[int] = np.asarray(mask.argmax(axis=1)).tolist()
    right_idx: list[int] = np.asarray(w - 1 - mask[:, ::-1].argmax(axis=1)).tolist()

    def cross(o: tuple[int, int], a: tuple[int, int], b: tuple[int, int]) -> int:
        return (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])

    left_chain: list[tuple[int, int]] = []
    for ry in row_indices:
        lx = left_idx[ry]
        for pt in ((lx, ry), (lx, ry + 1)):
            while len(left_chain) >= 2 and cross(left_chain[-2], left_chain[-1], pt) >= 0:
                left_chain.pop()
            left_chain.append(pt)

    right_chain: list[tuple[int, int]] = []
    for ry in reversed(row_indices):
        rx = right_idx[ry] + 1
        for pt in ((rx, ry + 1), (rx, ry)):
            while len(right_chain) >= 2 and cross(right_chain[-2], right_chain[-1], pt) >= 0:
                right_chain.pop()
            right_chain.append(pt)

    poly = left_chain + right_chain
    area2 = 0
    n = len(poly)
    for i in range(n):
        x_a, y_a = poly[i]
        x_b, y_b = poly[(i + 1) % n]
        area2 += x_a * y_b - y_a * x_b
    return float(min(1.0, abs(area2) / (2.0 * w * h)))


def analyze(img: Image.Image) -> IconMetrics:
    alpha = np.asarray(img)[:, :, 3]
    core = bbox_of(alpha > CORE_ALPHA)
    full = bbox_of(alpha > FULL_ALPHA)
    if core is None or full is None:
        raise AnalysisError("Icon has no opaque core")
    x0, y0, x1, y1 = core
    mask = alpha[y0:y1, x0:x1] > CORE_ALPHA
    h, w = mask.shape
    hx = ((np.arange(w, dtype=np.float64) + 0.5 - w / 2) / (w / 2)) ** 2
    hy = ((np.arange(h, dtype=np.float64) + 0.5 - h / 2) / (h / 2)) ** 2
    ellipse = (hy[:, None] + hx[None, :]) <= 1
    ellipse_iou = float((mask & ellipse).sum() / (mask | ellipse).sum())
    ix = min(w - 1, max(0, round(w * 0.08)))
    iy = min(h - 1, max(0, round(h * 0.08)))
    x_end = max(ix + 1, w - ix)
    y_end = max(iy + 1, h - iy)
    ring = np.concatenate(
        [mask[iy, ix:x_end], mask[h - 1 - iy, ix:x_end], mask[iy:y_end, ix], mask[iy:y_end, w - 1 - ix]]
    )
    strict = bbox_of(alpha > 250)
    canvas = max(img.size)
    # Opacity at the four corners of the core box distinguishes a square plate
    # from an already rounded one (the box may be non-square, so sample a small
    # square patch at each corner scaled to the shorter side).
    patch = max(1, round(min(w, h) * 0.02))
    corner_pixels = np.concatenate([
        alpha[y0:y0 + patch, x0:x0 + patch].ravel(),
        alpha[y0:y0 + patch, max(x0, x1 - patch):x1].ravel(),
        alpha[max(y0, y1 - patch):y1, x0:x0 + patch].ravel(),
        alpha[max(y0, y1 - patch):y1, max(x0, x1 - patch):x1].ravel(),
    ])
    corner_alpha = float(corner_pixels.mean() / 255.0) if corner_pixels.size else 1.0
    return IconMetrics(
        core_bbox=core,
        full_bbox=full,
        source_ratio=max(w, h) / canvas,
        strict_ratio=(
            max(strict[2] - strict[0], strict[3] - strict[1]) / canvas if strict else None
        ),
        width_ratio=w / canvas,
        height_ratio=h / canvas,
        fill=float(mask.mean()),
        ring=float(ring.mean()),
        ellipse_iou=ellipse_iou,
        aspect=w / h,
        cx=(x0 + x1) / 2,
        cy=(y0 + y1) / 2,
        corner_alpha=corner_alpha,
        hull_fill=_convex_hull_fill(mask),
    )


def classify(metrics: IconMetrics) -> Classification:
    # Shape descriptors suggest a class; they do not prove a semantic plate.
    if (
        CIRCLE_ASPECT_RANGE[0] <= metrics.aspect <= CIRCLE_ASPECT_RANGE[1]
        and metrics.ellipse_iou >= CIRCLE_IOU_MIN
    ):
        return Classification("plate-circle", "ellipse_silhouette", "high")
    if metrics.fill >= RECT_FILL_MIN and metrics.ring >= RECT_RING_MIN:
        return Classification("plate-rect", "filled_silhouette", "medium")
    return Classification("artwork", "ambiguous_preserve_artwork", "review")


def suggest_class(metrics: IconMetrics) -> str | None:
    """Suggest a class that the automatic table cannot prove on its own.

    A filled rectangular plate with fully opaque corners is a square plate;
    on a rounded desktop grid that reads as broken. Guard aspect ratio so
    rectangular cards (banners/tiles) are not distorted by squircle clipping.
    The suggestion is advisory only -- applying it requires an explicit per-icon
    rule.
    """
    if (metrics.fill >= RECT_FILL_MIN and metrics.ring >= RECT_RING_MIN
            and metrics.corner_alpha >= SHARP_CORNER_ALPHA
            and 0.85 <= metrics.aspect <= 1.18):
        return "plate-rounded"
    return None


@dataclass(frozen=True)
class Plan:
    action: str  # keep | enlarge | shrink | add_plate
    reason: str
    target_ratio: float
    inner_target_ratio: float | None
    scale: float

    def as_dict(self) -> dict[str, Any]:
        return {
            "action": self.action,
            "reason": self.reason,
            "target_ratio": self.target_ratio,
            "inner_target_ratio": self.inner_target_ratio,
            "scale": self.scale,
        }


def optical_target(metrics: IconMetrics, cls: str, target: float) -> float:
    """Compute an AOSP-style optically balanced target ratio from convex-hull fill.

    Squares have higher visual weight than circles of the same bounding edge,
    so we anchor on a standard squircle (fill ~0.927) and scale by sqrt(ref/fill)
    within bounded limits. Glyph plates and plate-rounded outputs produce a
    squircle silhouette and keep ``target`` directly.
    """
    if cls in ("glyph", "plate-rounded"):
        return target
    fill_val = metrics.hull_fill if metrics.hull_fill is not None else getattr(metrics, "fill", None)
    if fill_val is None or fill_val <= 0:
        return target
    raw = target * math.pow(SQUIRCLE_FILL_REF / max(fill_val, OPTICAL_FILL_MIN), 0.28)
    lo = max(0.50, target * 0.985)
    hi = min(max(target, 0.90), target * 1.045)
    return min(max(raw, lo), hi)


def plan(
    metrics: IconMetrics,
    cls: str,
    target: float = 0.83,
    deadband: float = 0.02,
    inner: float = 0.70,
) -> Plan:
    """Decide the action for one icon under the target/dead-band policy."""
    src = metrics.source_ratio
    if cls == "glyph":
        return Plan(
            action="add_plate",
            reason="reviewed_glyph",
            target_ratio=target,
            inner_target_ratio=target * inner,
            scale=target * inner / src,
        )
    eff = optical_target(metrics, cls, target)
    in_band = eff - deadband - 1e-9 <= src <= eff + deadband + 1e-9
    if in_band and cls != "plate-rounded":
        return Plan(
            action="keep",
            reason="within_deadband",
            target_ratio=eff,
            inner_target_ratio=None,
            scale=1.0,
        )
    action = "shrink" if src > eff + 1e-9 else "enlarge"
    reason = "round_plate" if in_band and cls == "plate-rounded" else "outside_deadband"
    return Plan(
        action=action,
        reason=reason,
        target_ratio=eff,
        inner_target_ratio=None,
        scale=eff / src,
    )
