#!/usr/bin/env python3
"""Build matched synthetic H.264 clips for the Windows decoder reorder benchmark."""

import argparse
import hashlib
import re
import subprocess
import tempfile
from pathlib import Path


FRAME_COUNT = 240
KEYFRAME_INTERVAL = 60
PREFIX = re.compile(rb"(\x00\x00\x00?\x01)")


def ffmpeg(*args):
    return subprocess.run(
        ["ffmpeg", "-nostdin", "-hide_banner", *args],
        capture_output=True,
        check=True,
    )


def encode(destination):
    ffmpeg(
        "-loglevel", "error",
        "-f", "lavfi",
        "-i", "testsrc2=size=1280x720:rate=60,drawgrid=width=48:height=32:thickness=1:color=white@0.25",
        "-frames:v", str(FRAME_COUNT),
        "-c:v", "h264_videotoolbox", "-allow_sw", "0", "-realtime", "1",
        "-profile:v", "high", "-level", "3.2", "-g", str(KEYFRAME_INTERVAL), "-bf", "0",
        "-b:v", "5529600", "-pix_fmt", "nv12", "-color_range", "pc",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        "-an", "-bsf:v", "h264_mp4toannexb,h264_metadata=aud=insert",
        "-f", "h264", str(destination),
    )


def trace_fields(source):
    output = ffmpeg(
        "-i", str(source), "-map", "0:v:0", "-c:v", "copy",
        "-bsf:v", "trace_headers", "-f", "null", "-",
    ).stderr.decode()
    fields = {}
    field_pattern = r"\]\s+(\d+)\s+(\w+)\s+[01]+\s+=\s+(\d+)"
    for offset, name, value in re.findall(field_pattern, output):
        fields.setdefault(name, set()).add((int(offset), int(value)))
    return fields


def require_field(fields, name, value):
    choices = fields.get(name, set())
    if len(choices) != 1:
        raise ValueError(f"expected one stable trace field {name}, got {choices}")
    offset, actual = next(iter(choices))
    if actual != value:
        raise ValueError(f"expected {name}={value}, got {actual}")
    return offset


def nal_kind(nal):
    return nal[0] & 0x1F


def split_annex_b(data):
    parts = PREFIX.split(data)
    if parts[0] or not parts[1:] or not all(parts[1:]):
        raise ValueError("invalid Annex B fixture")
    return parts


def verify_access_units(parts):
    units = []
    for nal in parts[2::2]:
        kind = nal_kind(nal)
        if kind == 9:
            units.append([])
        if not units:
            raise ValueError("first NAL must be an access-unit delimiter")
        units[-1].append(kind)
    if len(units) != FRAME_COUNT:
        raise ValueError(f"expected {FRAME_COUNT} access units, got {len(units)}")
    for index, unit in enumerate(units):
        picture = 5 if index % KEYFRAME_INTERVAL == 0 else 1
        if [kind for kind in unit if 1 <= kind <= 5] != [picture]:
            raise ValueError(f"unexpected picture type at access unit {index}")
        has_parameters = (
            7 in unit and 8 in unit and unit.index(7) < unit.index(8) < unit.index(5)
        )
        if picture == 5 and not has_parameters:
            raise ValueError(f"missing ordered SPS/PPS before IDR at access unit {index}")


def exp_golomb(value):
    significant_bits = f"{value + 1:b}"
    return "0" * (len(significant_bits) - 1) + significant_bits


def escape_rbsp(rbsp):
    nal = bytearray()
    zero_count = 0
    for value in rbsp:
        if zero_count == 2 and value <= 3:
            nal.append(3)
            zero_count = 0
        nal.append(value)
        zero_count = zero_count + 1 if value == 0 else 0
    return bytes(nal)


def restrict_reorder(nal, offset):
    rbsp = re.sub(rb"\x00\x00\x03(?=[\x00-\x03])", b"\x00\x00", nal[1:])
    bits = "".join(f"{byte:08b}" for byte in rbsp)
    offset -= 8  # trace_headers includes the NAL header byte.
    if offset < 0 or not re.fullmatch("010*", bits[offset:]):
        raise ValueError("expected absent bitstream restriction followed by RBSP trailing bits")
    # VUI restriction present, vectors may cross picture boundaries, four
    # specification defaults, no reordered frames, and one reference buffer.
    restrictions = "11" + "".join(exp_golomb(value) for value in (2, 1, 16, 16, 0, 1))
    bits = bits[:offset] + restrictions + "1"
    bits += "0" * (-len(bits) % 8)
    return nal[:1] + escape_rbsp(int(bits, 2).to_bytes(len(bits) // 8, "big"))


def decoded_checksums(source):
    return ffmpeg(
        "-v", "error", "-xerror", "-i", str(source), "-an", "-f", "framemd5", "-",
    ).stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output_directory", type=Path)
    directory = parser.parse_args().output_directory
    original_name = "vt-720p60-original.h264"
    restricted_name = "vt-720p60-low-reorder.h264"
    for name in (original_name, restricted_name):
        if (directory / name).exists():
            raise FileExistsError(directory / name)

    with tempfile.TemporaryDirectory() as temporary:
        original = Path(temporary) / original_name
        restricted = Path(temporary) / restricted_name
        encode(original)
        source = original.read_bytes()
        parts = split_annex_b(source)
        verify_access_units(parts)

        fields = trace_fields(original)
        require_field(fields, "profile_idc", 100)
        require_field(fields, "level_idc", 32)
        require_field(fields, "constraint_set3_flag", 0)
        require_field(fields, "max_num_ref_frames", 1)
        offset = require_field(fields, "bitstream_restriction_flag", 0)
        headers = {nal for nal in parts[2::2] if nal_kind(nal) == 7}
        if len(headers) != 1:
            raise ValueError("expected one unchanged SPS repeated throughout the source")
        header = headers.pop()
        new_header = restrict_reorder(header, offset)
        for index in range(2, len(parts), 2):
            if parts[index] == header:
                parts[index] = new_header
        updated = b"".join(parts)
        restricted.write_bytes(updated)
        verify_access_units(split_annex_b(updated))

        fields = trace_fields(restricted)
        require_field(fields, "bitstream_restriction_flag", 1)
        require_field(fields, "max_num_reorder_frames", 0)
        require_field(fields, "max_dec_frame_buffering", 1)
        checksums = decoded_checksums(original)
        if checksums != decoded_checksums(restricted):
            raise ValueError("decoded fixture frames differ")
        if sum(not line.startswith(b"#") for line in checksums.splitlines()) != FRAME_COUNT:
            raise ValueError("decoder did not emit the expected number of frames")

        directory.mkdir(parents=True, exist_ok=True)
        (directory / original_name).write_bytes(source)
        (directory / restricted_name).write_bytes(updated)
        print(f"Verified {FRAME_COUNT} identical decoded frames. Frame-MD5 manifest SHA-256:")
        print(hashlib.sha256(checksums).hexdigest())


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.stderr.decode(errors="replace")) from error
