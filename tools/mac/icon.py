#!/usr/bin/env python3
"""Generate Tinydroid.icns (multi-resolution macOS launcher icon) and optional DMG background PNG
from Tinydroid's official mascot geometry (assets/mascot.svg) using macOS CoreGraphics + iconutil.

Usage:
  python3 tools/mac/icon.py <out.icns> [--preview <out-512.png>] [--dmg-bg <out-bg.png>]
"""
import ctypes
import math
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

CG = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")


class CGPoint(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]


class CGSize(ctypes.Structure):
    _fields_ = [("width", ctypes.c_double), ("height", ctypes.c_double)]


class CGRect(ctypes.Structure):
    _fields_ = [("origin", CGPoint), ("size", CGSize)]


CG.CGColorSpaceCreateDeviceRGB.restype = ctypes.c_void_p
CG.CGColorSpaceRelease.argtypes = [ctypes.c_void_p]
CG.CGBitmapContextCreate.argtypes = [
    ctypes.c_void_p, ctypes.c_size_t, ctypes.c_size_t, ctypes.c_size_t,
    ctypes.c_size_t, ctypes.c_void_p, ctypes.c_uint32,
]
CG.CGBitmapContextCreate.restype = ctypes.c_void_p
CG.CGContextRelease.argtypes = [ctypes.c_void_p]
CG.CGContextSaveGState.argtypes = [ctypes.c_void_p]
CG.CGContextRestoreGState.argtypes = [ctypes.c_void_p]
CG.CGContextTranslateCTM.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
CG.CGContextScaleCTM.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
CG.CGContextRotateCTM.argtypes = [ctypes.c_void_p, ctypes.c_double]
CG.CGContextSetRGBFillColor.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double, ctypes.c_double, ctypes.c_double]
CG.CGContextSetRGBStrokeColor.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double, ctypes.c_double, ctypes.c_double]
CG.CGContextSetLineWidth.argtypes = [ctypes.c_void_p, ctypes.c_double]
CG.CGContextSetLineCap.argtypes = [ctypes.c_void_p, ctypes.c_int32]
CG.CGContextSetLineJoin.argtypes = [ctypes.c_void_p, ctypes.c_int32]
CG.CGContextBeginPath.argtypes = [ctypes.c_void_p]
CG.CGContextMoveToPoint.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
CG.CGContextAddLineToPoint.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
CG.CGContextAddPath.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
CG.CGContextFillPath.argtypes = [ctypes.c_void_p]
CG.CGContextStrokePath.argtypes = [ctypes.c_void_p]
CG.CGContextClip.argtypes = [ctypes.c_void_p]
CG.CGContextFillEllipseInRect.argtypes = [ctypes.c_void_p, CGRect]
CG.CGContextFillRect.argtypes = [ctypes.c_void_p, CGRect]
CG.CGPathCreateWithRoundedRect.argtypes = [CGRect, ctypes.c_double, ctypes.c_double, ctypes.c_void_p]
CG.CGPathCreateWithRoundedRect.restype = ctypes.c_void_p
CG.CGPathRelease.argtypes = [ctypes.c_void_p]
CG.CGColorCreateSRGB.argtypes = [ctypes.c_double, ctypes.c_double, ctypes.c_double, ctypes.c_double]
CG.CGColorCreateSRGB.restype = ctypes.c_void_p
CG.CGColorRelease.argtypes = [ctypes.c_void_p]
CG.CGContextSetShadowWithColor.argtypes = [ctypes.c_void_p, CGSize, ctypes.c_double, ctypes.c_void_p]
CG.CGGradientCreateWithColorComponents.argtypes = [
    ctypes.c_void_p, ctypes.POINTER(ctypes.c_double), ctypes.POINTER(ctypes.c_double), ctypes.c_size_t,
]
CG.CGGradientCreateWithColorComponents.restype = ctypes.c_void_p
CG.CGGradientRelease.argtypes = [ctypes.c_void_p]
CG.CGContextDrawLinearGradient.argtypes = [ctypes.c_void_p, ctypes.c_void_p, CGPoint, CGPoint, ctypes.c_uint32]


def write_png(path, w, h, raw_premul):
    """Unpremultiply RGBA8888 buffer from CGBitmapContext and write a standard PNG."""
    rows = bytearray()
    stride = w * 4
    for y in range(h):
        rows.append(0)  # PNG filter type None
        row = raw_premul[y * stride:(y + 1) * stride]
        out = bytearray(stride)
        for i in range(0, stride, 4):
            a = row[i + 3]
            if a == 255:
                out[i] = row[i]
                out[i + 1] = row[i + 1]
                out[i + 2] = row[i + 2]
                out[i + 3] = 255
            elif a > 0:
                out[i] = min(255, (row[i] * 255 + (a >> 1)) // a)
                out[i + 1] = min(255, (row[i + 1] * 255 + (a >> 1)) // a)
                out[i + 2] = min(255, (row[i + 2] * 255 + (a >> 1)) // a)
                out[i + 3] = a
        rows.extend(out)

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def rounded_rect(ctx, x, y, w, h, r):
    p = CG.CGPathCreateWithRoundedRect(CGRect(CGPoint(x, y), CGSize(w, h)), r, r, None)
    CG.CGContextAddPath(ctx, p)
    CG.CGPathRelease(p)


def draw_mascot_svg(ctx):
    """Draw assets/mascot.svg inside SVG coordinate space (0..200, y-down)."""
    CG.CGContextSaveGState(ctx)
    CG.CGContextTranslateCTM(ctx, -16.05, -21.27)
    CG.CGContextScaleCTM(ctx, 1.1605, 1.1605)

    def rotated_rrect(x, y, w, h, r, deg, cx, cy):
        CG.CGContextSaveGState(ctx)
        CG.CGContextTranslateCTM(ctx, cx, cy)
        CG.CGContextRotateCTM(ctx, math.radians(deg))
        CG.CGContextTranslateCTM(ctx, -cx, -cy)
        CG.CGContextSetRGBFillColor(ctx, 0x27 / 255.0, 0x47 / 255.0, 0xFF / 255.0, 1.0)
        rounded_rect(ctx, x, y, w, h, r)
        CG.CGContextFillPath(ctx)
        CG.CGContextRestoreGState(ctx)

    # Legs & body (#2747FF)
    rotated_rrect(54, 140, 29, 42, 11, 10, 68, 160)
    rotated_rrect(113, 138, 29, 42, 11, -17, 127, 158)
    rotated_rrect(26, 34, 148, 126, 43, -6, 100, 97)

    # Eyes (#FFF7EA sclera, #15120E pupils)
    def circle(cx, cy, r, col):
        CG.CGContextSetRGBFillColor(ctx, col[0] / 255.0, col[1] / 255.0, col[2] / 255.0, 1.0)
        CG.CGContextFillEllipseInRect(ctx, CGRect(CGPoint(cx - r, cy - r), CGSize(r * 2, r * 2)))

    cream = (0xFF, 0xF7, 0xEA)
    ink = (0x15, 0x12, 0x0E)
    circle(76, 96, 18, cream)
    circle(82.8, 96.0, 8.5, ink)
    circle(128, 86, 28, cream)
    circle(138.5, 86.0, 13.5, ink)
    CG.CGContextRestoreGState(ctx)


def render_icon(size, out_png):
    """Render a macOS HIG squircle icon at `size x size` pixels."""
    buf = (ctypes.c_ubyte * (size * size * 4))()
    cs = CG.CGColorSpaceCreateDeviceRGB()
    ctx = CG.CGBitmapContextCreate(buf, size, size, 8, size * 4, cs, 1)  # kCGImageAlphaPremultipliedLast
    s = size / 1024.0
    CG.CGContextScaleCTM(ctx, s, s)

    # macOS rounded-square tile (824x824 centered at 512,512, radius 185) with subtle drop shadow
    inset = 100.0
    tile = 824.0
    rad = 185.0
    CG.CGContextSaveGState(ctx)
    shadow = CG.CGColorCreateSRGB(0.05, 0.08, 0.20, 0.24)
    CG.CGContextSetShadowWithColor(ctx, CGSize(0.0, -14.0), 26.0, shadow)
    CG.CGContextSetRGBFillColor(ctx, 1.0, 0.969, 0.918, 1.0)
    rounded_rect(ctx, inset, inset, tile, tile, rad)
    CG.CGContextFillPath(ctx)
    CG.CGColorRelease(shadow)
    CG.CGContextRestoreGState(ctx)

    # Warm cream gradient clipped inside the squircle
    CG.CGContextSaveGState(ctx)
    rounded_rect(ctx, inset, inset, tile, tile, rad)
    CG.CGContextClip(ctx)
    comps = (ctypes.c_double * 8)(
        1.000, 0.984, 0.949, 1.0,  # top (#FFFBF2)
        0.965, 0.918, 0.843, 1.0,  # bottom (#F6EAD7)
    )
    locs = (ctypes.c_double * 2)(0.0, 1.0)
    grad = CG.CGGradientCreateWithColorComponents(cs, comps, locs, 2)
    CG.CGContextDrawLinearGradient(ctx, grad, CGPoint(512.0, inset + tile), CGPoint(512.0, inset), 0)
    CG.CGGradientRelease(grad)

    # Flip Y for SVG coordinates, center mascot cleanly inside the tile
    CG.CGContextSaveGState(ctx)
    CG.CGContextTranslateCTM(ctx, 0.0, 1024.0)
    CG.CGContextScaleCTM(ctx, 1.0, -1.0)
    # Soft mascot drop shadow
    mshadow = CG.CGColorCreateSRGB(0x27 / 255.0, 0x47 / 255.0, 0xFF / 255.0, 0.18)
    CG.CGContextSetShadowWithColor(ctx, CGSize(0.0, -10.0), 18.0, mshadow)
    CG.CGContextTranslateCTM(ctx, 196.0, 200.0)
    CG.CGContextScaleCTM(ctx, 3.16, 3.16)
    draw_mascot_svg(ctx)
    CG.CGColorRelease(mshadow)
    CG.CGContextRestoreGState(ctx)

    # Delicate inner rim so the squircle stays crisp on both Light & Dark Docks
    CG.CGContextSetRGBStrokeColor(ctx, 0.08, 0.10, 0.18, 0.10)
    CG.CGContextSetLineWidth(ctx, 3.0)
    rounded_rect(ctx, inset + 1.5, inset + 1.5, tile - 3.0, tile - 3.0, rad - 1.5)
    CG.CGContextStrokePath(ctx)
    CG.CGContextRestoreGState(ctx)

    CG.CGContextRelease(ctx)
    CG.CGColorSpaceRelease(cs)
    write_png(out_png, size, size, bytes(buf))


def render_dmg_bg(out_png, w=600, h=360):
    """Render a crisp 600x360 DMG background with a drag-to-Applications arrow."""
    buf = (ctypes.c_ubyte * (w * h * 4))()
    cs = CG.CGColorSpaceCreateDeviceRGB()
    ctx = CG.CGBitmapContextCreate(buf, w, h, 8, w * 4, cs, 1)

    # Clean warm-cream background matching Tinydroid's palette
    comps = (ctypes.c_double * 8)(
        0.996, 0.980, 0.945, 1.0,
        0.957, 0.914, 0.847, 1.0,
    )
    locs = (ctypes.c_double * 2)(0.0, 1.0)
    grad = CG.CGGradientCreateWithColorComponents(cs, comps, locs, 2)
    CG.CGContextDrawLinearGradient(ctx, grad, CGPoint(w / 2.0, h), CGPoint(w / 2.0, 0.0), 0)
    CG.CGGradientRelease(grad)

    # Subtle rounded drop-target halo on right side & app halo on left side
    for cx in (165.0, 435.0):
        CG.CGContextSetRGBFillColor(ctx, 0x27 / 255.0, 0x47 / 255.0, 0xFF / 255.0, 0.05)
        rounded_rect(ctx, cx - 72.0, h - 185.0 - 72.0, 144.0, 144.0, 28.0)
        CG.CGContextFillPath(ctx)

    # Crisp #2747FF arrow pointing from left icon (165) to right Applications folder (435)
    ay = h - 185.0
    CG.CGContextSetRGBStrokeColor(ctx, 0x27 / 255.0, 0x47 / 255.0, 0xFF / 255.0, 0.85)
    CG.CGContextSetLineWidth(ctx, 6.0)
    CG.CGContextSetLineCap(ctx, 1)   # kCGLineCapRound
    CG.CGContextSetLineJoin(ctx, 1)  # kCGLineJoinRound
    CG.CGContextBeginPath(ctx)
    CG.CGContextMoveToPoint(ctx, 262.0, ay)
    CG.CGContextAddLineToPoint(ctx, 336.0, ay)
    CG.CGContextMoveToPoint(ctx, 318.0, ay + 16.0)
    CG.CGContextAddLineToPoint(ctx, 338.0, ay)
    CG.CGContextAddLineToPoint(ctx, 318.0, ay - 16.0)
    CG.CGContextStrokePath(ctx)

    CG.CGContextRelease(ctx)
    CG.CGColorSpaceRelease(cs)
    write_png(out_png, w, h, bytes(buf))


def main():
    args = sys.argv[1:]
    if not args:
        sys.exit("usage: icon.py [out.icns] [--preview <png>] [--dmg-bg <png>]")
    out_icns = None
    preview = None
    dmg_bg = None
    i = 0
    while i < len(args):
        if args[i] == "--preview" and i + 1 < len(args):
            preview = args[i + 1]
            i += 2
        elif args[i] == "--dmg-bg" and i + 1 < len(args):
            dmg_bg = args[i + 1]
            i += 2
        elif out_icns is None:
            out_icns = args[i]
            i += 1
        else:
            i += 1

    if dmg_bg:
        os.makedirs(os.path.dirname(os.path.abspath(dmg_bg)), exist_ok=True)
        render_dmg_bg(dmg_bg)
    if not out_icns:
        return

    tmp = tempfile.mkdtemp(prefix="tinydroid-icon-")
    try:
        iconset = os.path.join(tmp, "Tinydroid.iconset")
        os.makedirs(iconset)
        specs = [
            ("icon_16x16.png", 16),
            ("icon_16x16@2x.png", 32),
            ("icon_32x32.png", 32),
            ("icon_32x32@2x.png", 64),
            ("icon_128x128.png", 128),
            ("icon_128x128@2x.png", 256),
            ("icon_256x256.png", 256),
            ("icon_256x256@2x.png", 512),
            ("icon_512x512.png", 512),
            ("icon_512x512@2x.png", 1024),
        ]
        cache = {}
        for name, sz in specs:
            dst = os.path.join(iconset, name)
            if sz in cache:
                shutil.copyfile(cache[sz], dst)
            else:
                render_icon(sz, dst)
                cache[sz] = dst
        os.makedirs(os.path.dirname(os.path.abspath(out_icns)), exist_ok=True)
        subprocess.run(["/usr/bin/iconutil", "-c", "icns", iconset, "-o", out_icns], check=True)
        if preview:
            shutil.copyfile(cache[512], preview)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
