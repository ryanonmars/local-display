"""Estimate screen-to-screen mirror lag from a single *local* high-speed movie.

Run tagged-motion --optical-reference 15 while mirroring. Film both displays
side by side, same camera scanline, near-normal incidence, tripod, short exposure.
Use the original constant-cadence movie, not exported slow motion or interpolated
footage. Supply physical camera Hz and the left edge, centre Y and width (pixels)
of each 40-cell stripe in the auto-rotated video. Exclude bezels and letterboxing.
This is differential screen lag. It excludes input and the source display's
own latency. Gap and recovery metrics use visible stripe changes, not the
camera's sample rate as a display rate. Unreadable boundaries are censored.
No optical data is collected without a supplied recording.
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


def cadence(appearances, tick):
    gaps = []
    holds = []
    previous = None
    for n, (index, erased) in appearances.items():
        if previous is not None:
            prior, start, errors = previous
            if start is not None and index is not None and errors == erased:
                gap = (index - start) * tick
                gaps.append(gap)
                if gap >= 80:
                    holds.append((prior, n))
        previous = n, index, erased
    return dict(intervals=len(gaps), excluded_intervals=len(appearances)-1-len(gaps),
                gaps_ms=distribution(gaps), holds80=len(holds)), holds


def recovery(receiver, holds, lag, tick):
    # As in the software trace, measure from the last pre-hold appearance
    # to the first of five consecutive fresh frames. Match the 60 Hz stimulus.
    tags = list(receiver)
    positions = {n: i for i, n in enumerate(tags)}
    durations = []
    for prior, next_tag in holds:
        if prior not in lag:
            continue
        start, errors = receiver[prior]
        consecutive = 0
        for i in range(positions[next_tag], len(tags)):
            n = tags[i]
            index, erased = receiver[n]
            if index is None or erased != errors or (index - start) * tick > 2000:
                break
            if n in lag and lag[n] <= lag[prior] + 1000 / 60:
                consecutive += 1
                if consecutive == 5:
                    durations.append((receiver[tags[i-4]][0] - start) * tick)
                    break
            else:
                consecutive = 0
    return durations


def compare(rows, hz):
    if not 120 <= hz <= 1000:
        raise ValueError("provide the original high-speed capture cadence (120–1000 Hz)")
    tick = 1000 / hz
    first = [{}, {}]
    rejected = [0, 0]
    current = [0, 0]
    readable = [False, False]
    count = 0
    for index, pair in enumerate(rows):
        count += 1
        for j in range(2):
            n = tag(pair[j])
            if n is None:
                rejected[j] += 1
                readable[j] = False
                continue
            if n < current[j]:
                raise ValueError("tag regression or multiple runs; use a single clean take")
            # If the preceding sample is missing, the onset might be earlier.
            first[j].setdefault(n, (index if readable[j] else None, rejected[j]))
            readable[j] = True
            current[j] = n
    a, b = first
    lag = {n: (b[n][0] - a[n][0]) * tick for n in a.keys() & b.keys()
           if a[n][0] is not None and b[n][0] is not None}
    if len(lag) < 30:
        raise ValueError("too few matching tags; check alignment, exposure and input")
    source, _ = cadence(a, tick)
    receiver, holds = cadence(b, tick)
    recovered = recovery(b, holds, lag, tick)
    return dict(camera_frames=count, unreadable=rejected, distinct=[len(a), len(b)],
                matched=len(lag), tick_ms=round(tick, 3),
                screen_difference_ms=distribution(lag.values()),
                source=source, receiver=receiver, recovery_ms=distribution(recovered),
                unconfirmed_recovery=len(holds)-len(recovered))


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
