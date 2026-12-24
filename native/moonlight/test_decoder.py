"""Exercise the actual helper with synthetic single-frame Annex B streams."""

import argparse
import os
import struct
import subprocess
import tempfile
from pathlib import Path


def records(data):
    while data:
        kind, length = struct.unpack_from("<cI", data)
        if length > len(data) - 5:
            raise ValueError("truncated helper output")
        yield kind, data[5 : 5 + length]
        data = data[5 + length :]


def run(helper, codec, decoder, fixture, size):
    result = subprocess.run(
        [helper, "decode-test", codec, decoder, fixture, str(size[0]), str(size[1])],
        capture_output=True,
        timeout=20,
    )
    messages = list(records(result.stdout))
    if result.returncode or [k for k, _ in messages] != [b"H", b"D", b"F"]:
        raise RuntimeError(f"helper exit {result.returncode}, records {messages[:2]}")
    assert messages[0][1] == b"\x01"
    actual = messages[1][1].decode("ascii")
    if decoder == "software":
        assert actual == "software"
    width, height, serial = struct.unpack_from("<III", messages[2][1])
    assert (width, height, serial) == (*size, 1)
    pixels = messages[2][1][12:]
    assert len(pixels) == width * height * 4
    assert all(alpha == 255 for alpha in pixels[3::4])
    assert all(r > 200 and g < 40 and b < 40 for r, g, b in zip(
        pixels[0::4], pixels[1::4], pixels[2::4]
    ))
    print(f"{width}x{height} {codec}, requested {decoder}, actual {actual}, RGBA verified")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("helper", type=Path)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        for codec, encoder in [("h264", "libx264"), ("hevc", "libx265")]:
            for size in [(128, 72), (1920, 1080), (2560, 1440)]:
                fixture = Path(directory) / f"{size[0]}.{codec}"
                subprocess.run(
                    [args.ffmpeg, "-v", "error", "-f", "lavfi", "-i",
                     f"color=red:s={size[0]}x{size[1]}:r=60", "-frames:v", "1", "-c:v", encoder,
                     "-preset", "ultrafast", "-tune", "zerolatency", "-f", codec, fixture],
                    check=True, capture_output=True, timeout=30,
                )
                for decoder in ("software", "hardware"):
                    run(args.helper.resolve(), codec, decoder, fixture, size)
        result = subprocess.run(
            [args.helper.resolve(), "stream", "127.0.0.1", "47989", "1920", "1080",
             "60", "20000", "h264", "hardware", "paired-only"],
            env={**os.environ, "LOCALAPPDATA": directory},
            input=b"", capture_output=True, timeout=10,
        )
        messages = list(records(result.stdout))
        assert result.returncode == 1 and messages[1][0] == b"E" and b"not paired" in messages[1][1]
        assert not list(Path(directory).rglob("*.dpapi"))
        print("Unpaired automatic connection refused without generating credentials")


if __name__ == "__main__":
    main()
