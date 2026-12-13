"""Local AVC and optional HEVC comparison with fresh hardware sessions and identical NV12 inputs.

Requires the macOS SDK, FFmpeg, and ImageMagick. The reference uses a system-supplied
animal photograph, stock fonts, deterministic text and a locally generated motion pattern.
Pass --video with a known local test clip for natural motion. Nothing is uploaded.
"""
import argparse
import csv
import hashlib
import json
import math
from pathlib import Path
import statistics
import subprocess

HERE = Path(__file__).resolve().parent
FPS = 60
REGIONS = ("light", "dark", "photo", "motion")
# Name, time window (ms), peak/target ratio, target multiplier, encoder policy.
PROFILES = {
    "average": (0, 1, 1, "stock"),
    "offline": (0, 1, 1, "offline"),
    "sparse": (0, 1, 1, "sparse"),
    "demand": (0, 1, 1, "demand"),
    "demand-step": (0, 1, 1, "demand-step"),
    "cap100": (100, 1.5, 1, "stock"),
    "cap100x2": (100, 2, 1, "stock"),
    "cap150": (150, 1.5, 1, "stock"),
    "average-higher": (0, 1, 1.5, "stock"),
    "cap100-higher": (100, 1.5, 1.5, "stock"),
    "lowlat": (0, 1, 1, "lowlat"),
    "lowlat-higher": (0, 1, 1.5, "lowlat"),
    "speed": (0, 1, 1, "speed"),
    "double-clock": (0, 1, 2, "double-clock"),
    "vbv100": (100, 1.5, 1, "vbv"),
    "hevc": (0, 1, 1, "hevc"),
    "hevc-offline": (0, 1, 1, "hevc-offline"),
    "hevc-75": (0, 1, .75, "hevc-offline"),
    "hevc-50": (0, 1, .50, "hevc-offline"),
    # Match the Build 4 recovery-driven GOP before comparing codec budgets.
    "hevc-demand": (0, 1, 1, "hevc-demand"),
    "hevc-demand-75": (0, 1, .75, "hevc-demand"),
    "hevc-demand-50": (0, 1, .50, "hevc-demand"),
}


def elementary_stream(arm):
    return arm / ("stream.hevc" if arm.name.startswith("hevc") else "stream.h264")


def ffmpeg(*args, cwd=None):
    subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
                    "-filter_complex_threads", "2", *map(str, args)], cwd=cwd, check=True)


def card(path, width, height, dark):
    bg, fg, accent = ("#24262a", "#e6e8ed", "#e0aa90") if dark else ("#f6f4f1", "#282a2c", "#914626")
    command = ["magick", "-size", f"{width}x{height}", f"xc:{bg}",
               "-font", "/System/Library/Fonts/Menlo.ttc", "-gravity", "NorthWest"]
    snippets = ["let value = samples[i].output_ms / 1000;", "const EDGE = 0x1F; // l I O 0 1 |",
                "pub fn update(&mut self) -> Option<u64> {", "  read(buffer, offset + 8)?;",
                "0123456789  AaBbCcDd  mmnn  {}  []  ->", "  return Some(time.elapsed());"]
    for y in range(6, height - 14, 19):
        line = y // 19
        size = (10, 12, 14, 16)[line % 4]
        row = f"{line:03}  {snippets[line % len(snippets)]}   "
        command.extend(["-pointsize", str(size), "-fill", accent if line % 6 == 2 else fg,
                        "-annotate", f"+8+{y}", row * 3])
    subprocess.run([*command, str(path)], check=True)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def width_for(h):
    return 2732 if h == 2048 else h * 16 // 9


def source_fixture(root, h, frames, photo, video, scroll_dark=False):
    w = width_for(h)
    tw, th = w // 2, h // 2
    ref = root / "reference.nv12"
    manifest = root / "reference.json"
    inputs = {"frames": frames, "width": w, "height": h, "photo_sha256": digest(photo),
              "video_sha256": digest(video) if video else "FFmpeg testsrc2 at 60 Hz",
              "source_version": 2}
    if scroll_dark:
        inputs["scrolling_text"] = "dark"
    if ref.exists() or manifest.exists():
        expected = json.loads(manifest.read_text())
        if expected["inputs"] != inputs or ref.stat().st_size != frames * w * h * 3 // 2 or digest(ref) != expected["nv12_sha256"]:
            raise ValueError("Reference inputs changed; use a new output directory.")
        return
    card(root / "light.png", tw, th + 256, False)
    card(root / "dark.png", tw, th + 256, True)
    subprocess.run(["magick", str(photo), "-auto-orient", "-colorspace", "sRGB",
                    "-resize", f"{tw+128}x{th+128}^", "-gravity", "Center",
                    "-extent", f"{tw+128}x{th+128}", str(root / "photo.png")], check=True)
    stills = []
    for name in ("light", "dark", "photo"):
        stills += ["-loop", "1", "-framerate", str(FPS), "-i", root / f"{name}.png"]
    moving = (["-protocol_whitelist", "file,pipe", "-stream_loop", "-1", "-i", video.resolve()] if video else
              ["-f", "lavfi", "-i", f"testsrc2=size={tw}x{th}:rate={FPS}"])
    # One text region scrolls, one stays static. The photograph slowly pans.
    scroll = "'mod(2*n,256)'"
    light_y, dark_y = ("0", scroll) if scroll_dark else (scroll, "0")
    graph = (f"[0:v]crop={tw}:{th}:0:{light_y},format=yuv444p[l];"
             f"[1:v]crop={tw}:{th}:0:{dark_y},format=yuv444p[d];"
             f"[2:v]crop={tw}:{th}:'floor(64+60*sin(n/65))':'floor(64+60*cos(n/75))',format=yuv444p[p];"
             f"[3:v]fps={FPS},scale={tw}:{th}:force_original_aspect_ratio=increase,"
             f"crop={tw}:{th},setsar=1,format=yuv444p[v];"
             "[l][d]hstack[top];[p][v]hstack[bottom];[top][bottom]vstack,"
             "scale=in_range=tv:out_range=pc:out_color_matrix=bt709,format=nv12[out]")
    ffmpeg(*stills, *moving, "-filter_complex", graph, "-map", "[out]", "-frames:v", frames,
           "-threads:v", "1", "-f", "rawvideo", ref)
    if ref.stat().st_size != frames * w * h * 3 // 2:
        raise ValueError("Incomplete reference clip")
    manifest.write_text(json.dumps({"inputs": inputs, "nv12_sha256": digest(ref)}, indent=2))


def align_tail(encoded, scores, frames, repeats):
    """Score indices restart at the reference wrap. Preserve original stream ordinals."""
    if len(encoded) != frames * repeats or len(scores) != frames:
        raise ValueError("Score count mismatch")
    if any(int(row["frame"]) != i for i, row in enumerate(encoded)):
        raise ValueError("Encoder history is not contiguous")
    if any(int(row["frame"]) != i for i, row in enumerate(scores)):
        raise ValueError("Frame alignment mismatch")
    return [dict(row, **{k: float(v) for k, v in score.items() if k != "frame"})
            for row, score in zip(encoded[-frames:], scores)]


def summarize_stream(history):
    sizes = [int(row["bytes"]) for row in history]
    indices = [int(row["frame"]) for row in history if int(row["key"])]
    if not indices or indices[0] != 0 or min(sizes) <= 0:
        raise ValueError("Missing initial sync or empty access unit")
    return dict(pictures=len(sizes), syncs=len(indices), last_sync=indices[-1],
                peak_bytes=max(sizes),
                peak_six_bytes=max(sum(sizes[i:i+6]) for i in range(len(sizes)-5)),
                avg_mbps=round(sum(sizes)*8*FPS/len(sizes)/1e6, 4))


def measure(root, arm, height, frames, repeats):
    ref = root / "reference.nv12"
    # Decode every dependency, then compare the last complete repetition to
    # the same input pixels. A seek would test a different decoder history.
    offset = frames * (repeats-1)
    last = f"trim=start_frame={offset}," if offset else ""
    decode = ["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-threads", "2", "-i", str(elementary_stream(arm)),
              "-vf", last + "scale=in_range=pc:out_range=pc,format=nv12", "-threads", "1", "-fps_mode", "passthrough",
              "-f", "rawvideo", "pipe:1"]
    with subprocess.Popen(decode, stdout=subprocess.PIPE) as decoder, (arm / "scores.csv").open("x") as out:
        try:
            subprocess.run([root / "quality-score", str(height), str(frames), ref],
                           stdin=decoder.stdout, stdout=out, check=True)
        finally:
            decoder.stdout.close()
        if decoder.wait():
            raise ValueError("Software reference decoder failed")
    with (arm / "frames.csv").open() as f, (arm / "scores.csv").open() as q:
        history = list(csv.DictReader(f))
        results = align_tail(history, list(csv.DictReader(q)), frames, repeats)
        summary = summarize_stream(history)
    with (arm / "quality.csv").open("x", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=results[0])
        writer.writeheader()
        writer.writerows(results)
    print("  complete stream", summary, flush=True)
    report_window(height, arm.name, results)


def report_window(height, name, results):
    keys = [r for r in results if int(r["frame"]) and int(r["key"])]
    sizes = [int(r["bytes"]) for r in results]
    peak_100ms = max(sum(sizes[i:i+6]) for i in range(len(sizes)-5)) / 1000
    sync_size = f"{statistics.median(int(r['bytes']) for r in keys)/1000:.1f}" if keys else "unavailable"
    print(f"{height} {name} scored_from={results[0]['frame']} scored={len(results)}"
          f" peak_100ms_kB={peak_100ms:.1f} sync={len(keys)} sync_kB_med={sync_size}"
          f" scored_Mbps={sum(sizes)*8*FPS/len(results)/1e6:.2f}", flush=True)
    for region in REGIONS:
        score = f"{region}_ssim_Y"
        all_scores = sorted(r[score] for r in results)
        # Index zero has no previous error in the scorer. Do not treat
        # the absent temporal sample as zero, even if it is a renewal.
        print(f"  {region}: Y_SSIM_p05={all_scores[math.ceil(len(all_scores)*.05)-1]:.5f}"
              f" Y_PSNR_med={statistics.median(r[f'{region}_psnr_y'] for r in results[1:]):.2f}"
              f" edges_75pct_med={statistics.median(r[f'{region}_edge75_pct'] for r in results[1:]):.3f}"
              f" temporal_MAE_med={statistics.median(r[f'{region}_temporal_mae'] for r in results[1:]):.3f}", flush=True)
        if not keys:
            continue
        temporal = [r[f'{region}_temporal_mae'] for r in keys if r is not results[0]]
        change = f"{statistics.median(temporal):.3f}" if temporal else "unavailable"
        print(f"  {region}: sync_Y_SSIM={statistics.median(r[score] for r in keys):.5f}"
              f" sync_Y_PSNR={statistics.median(r[f'{region}_psnr_y'] for r in keys):.2f}"
              f" sync_edges_75pct={statistics.median(r[f'{region}_edge75_pct'] for r in keys):.2f}"
              f" sync_temporal_MAE={change}",
              flush=True)


def crops(root, height, arms, frame):
    """Save exact-pixel row crops (scrolling text, code, photo, motion)."""
    w, h = width_for(height), height
    output = root / "crops"
    output.mkdir(exist_ok=True)
    panels = []
    # Fix the source frame index across policies, even if any extra IDRs occur.
    for name in ("source", *arms):
        path = output / f"{name}-frame{frame}.png"
        if not path.exists():
            if name == "source":
                inputs = ["-f", "rawvideo", "-pixel_format", "nv12", "-video_size", f"{w}x{h}",
                          "-framerate", FPS, "-i", root / "reference.nv12"]
            else:
                inputs = ["-threads", "2", "-i", elementary_stream(root / name)]
            # Convert luma/chroma to RGB identically for both inputs; never
            # resize the reviewed pixels. Offset to inspect the photo centre.
            rects = [(8, 24), (w//2+8, 24), (w//4-180, 3*h//4-48), (w//2+85, h//2+15)]
            graph = [f"[0:v]select='eq(n,{frame})',scale=in_color_matrix=bt709:in_range=pc:out_range=pc,"
                     "format=rgb24,split=4[x0][x1][x2][x3]"]
            for i, (x, y) in enumerate(rects):
                graph.append(f"[x{i}]crop=360:96:{x}:{y}[v{i}]")
            graph.append("[v0][v1][v2][v3]vstack=inputs=4[out]")
            ffmpeg(*inputs, "-filter_complex", ";".join(graph), "-map", "[out]", "-frames:v", 1,
                   "-threads", "1", path)
        panels.extend(["-label", name, str(path)])
    subprocess.run(["magick", "montage", "-font", "/System/Library/Fonts/Menlo.ttc", "-pointsize", "13",
                    *panels, "-background", "#202020", "-fill", "#efefef", "-tile", "x1",
                    "-geometry", "+2+2", str(output / f"comparison-frame{frame}.png")], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--height", type=int, choices=[720, 1080, 1440, 2048], required=True)
    parser.add_argument("--frames", type=int, default=241)
    parser.add_argument("--repeats", type=int, default=1,
                        help="repeat the reference in a single encoder session and score only the final loop")
    parser.add_argument("--profiles", nargs="+", choices=PROFILES,
                        default=[p for p in PROFILES if not p.startswith("hevc") and p != "demand-step"],
                        help="demand-step requires --repeats 4 (100/75/75/100%%). "
                             "frames.csv covers all loops, decoded scores cover the final loop.")
    stages = parser.add_mutually_exclusive_group()
    stages.add_argument("--source-only", action="store_true")
    stages.add_argument("--encode-only", action="store_true")
    stages.add_argument("--analyze-only", action="store_true",
                        help="measure existing elementary streams without using the hardware encoder")
    parser.add_argument("--photo", type=Path, default=Path("/Library/User Pictures/Animals/Zebra.heic"))
    parser.add_argument("--video", type=Path)
    parser.add_argument("--scroll-dark", action="store_true",
                        help="scroll the dark code sample and keep light text stationary")
    stages.add_argument("--crops-only", action="store_true",
                        help="compare already encoded profiles without recompression")
    args = parser.parse_args()
    if not 121 <= args.frames <= 900:
        parser.error("use 121–900 frames")
    if args.repeats < 1 or args.frames * args.repeats > 20000:
        parser.error("use at least one repetition and at most 20,000 total pictures")
    if "demand-step" in args.profiles and args.repeats != 4:
        parser.error("demand-step needs four consecutive loops in one session")
    if args.repeats != 1 and args.crops_only:
        parser.error("crops are for single-pass streams only")
    root = (args.directory / str(args.height)).resolve()
    root.mkdir(parents=True, exist_ok=True)
    if args.crops_only:
        for f in (60, 61, 90, 120, 121):
            if f >= args.frames:
                continue
            crops(root, args.height, args.profiles, f)
        return
    source_fixture(root, args.height, args.frames, args.photo, args.video, args.scroll_dark)
    if args.source_only:
        return
    exe = root / "quality-encode"
    frameworks = [arg for name in ("Foundation", "CoreMedia", "CoreVideo", "VideoToolbox")
                  for arg in ("-framework", name)]
    subprocess.run(["xcrun", "clang", "-O2", "-fobjc-arc", "-Wall", "-Wextra", "-Werror",
                    *frameworks,
                    HERE / "quality-encode.m", "-o", exe], check=True)
    subprocess.run(["xcrun", "clang", "-O3", "-Wall", "-Wextra", "-Werror",
                    HERE / "quality-score.c", "-o", root / "quality-score"], check=True)
    base = width_for(args.height) * args.height * FPS // 10
    for name in args.profiles:
        ms, peak, scale, encoder = PROFILES[name]
        arm = root / name
        if not args.analyze_only:
            arm.mkdir()
            with (arm / "frames.csv").open("x") as out, (arm / "encoder.log").open("x") as diagnostics:
                subprocess.run([exe, str(args.height), str(args.frames), str(round(base*scale)), str(ms),
                                str(peak), encoder, root / "reference.nv12", elementary_stream(arm), str(args.repeats)],
                               stdout=out, stderr=diagnostics, check=True)
        if not args.encode_only:
            measure(root, arm, args.height, args.frames, args.repeats)


if __name__ == "__main__":
    main()
