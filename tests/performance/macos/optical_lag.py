"""Estimate screen-to-screen mirror lag from a single *local* high-speed movie.

Run tagged-motion --optical-reference 15 while mirroring. Film both displays
side by side, same camera scanline, near-normal incidence, tripod, short exposure.
Use the original constant-cadence movie, not exported slow motion or interpolated
footage. Supply physical camera Hz and the left edge, centre Y and width (pixels)
of each 40-cell stripe in the auto-rotated video. Exclude bezels and letterboxing.
This is differential screen lag. It excludes input and the source display's
own latency. No optical data is collected without a supplied recording.
"""
import argparse
from pathlib import Path
import subprocess
from gop_trial import distribution


def tag(row):
    if len(row) != 40 or max(row) - min(row) < 60:
        return None
    threshold = (min(row) + max(row)) / 2
    if any(abs(x - threshold) < 12 for x in row):
        return None
    bits = sum((x > threshold) << i for i, x in enumerate(row))
    seq = (bits >> 8) & 65535
    if bits & 255 != 0xa5 or (bits >> 24) ^ seq != 65535 or not seq:
        return None
    return seq


def compare(rows, hz):
    first = [{}, {}]
    rejected = [0, 0]
    current = [0, 0]
    count = 0
    for index, pair in enumerate(rows):
        count += 1
        for j in range(2):
            n = tag(pair[j])
            if n is None:
                rejected[j] += 1
                continue
            if n < current[j]:
                raise ValueError("tag regression or multiple runs; use a single clean take")
            first[j].setdefault(n, index)
            current[j] = n
    a, b = first
    shared = sorted(a.keys() & b.keys())
    # Boundary tags can already be present when recording starts.
    shared = [n for n in shared if min(a[n], b[n]) > 0]
    if len(shared) < 30:
        raise ValueError("too few matching tags; check alignment, exposure and input")
    lag = [(b[n] - a[n]) * 1000 / hz for n in shared]
    return dict(camera_frames=count, unreadable=rejected, distinct=[len(a), len(b)],
                matched=len(shared), tick_ms=round(1000/hz, 3),
                screen_difference_ms=distribution(lag))


def samples(movie, regions):
    # Sample each cell at its centre using nearest-neighbour scaling.
    filters = []
    for label, (x, y, width) in zip("ab", regions):
        if not (0 <= x <= 16384 and 1 <= y <= 16384 and 200 <= width <= 16384):
            raise ValueError("invalid or too narrow stripe")
        filters.append(f"[0:v]format=gray,crop={width}:3:{x}:{y-1},"
                       f"scale=40:1:flags=neighbor[{label}]")
    graph = ";".join(filters + ["[a][b]hstack[out]"])
    cmd = ["ffmpeg", "-v", "error", "-nostdin", "-protocol_whitelist", "file,pipe",
           "-threads", "2", "-i", str(movie.resolve(strict=True)), "-filter_complex", graph,
           "-map", "[out]", "-fps_mode", "passthrough", "-frames:v", "24000", "-threads", "1",
           "-pix_fmt", "gray", "-f", "rawvideo", "pipe:1"]
    with subprocess.Popen(cmd, stdout=subprocess.PIPE) as process:
        try:
            while row := process.stdout.read(80):
                if len(row) != 80:
                    raise ValueError("truncated recording")
                yield row[:40], row[40:]
            if process.wait():
                raise ValueError("camera decode failed")
        finally:
            if process.poll() is None:
                process.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("movie", type=Path)
    parser.add_argument("--camera-hz", type=float, required=True)
    for key in ("--source", "--receiver"):
        parser.add_argument(key, type=int, nargs=3, required=True, metavar=("X", "Y", "WIDTH"))
    args = parser.parse_args()
    if not 120 <= args.camera_hz <= 1000:
        parser.error("provide the original high-speed capture cadence (120–1000 Hz)")
    print(compare(samples(args.movie, (args.source, args.receiver)), args.camera_hz))
