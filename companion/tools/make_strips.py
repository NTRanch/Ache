#!/usr/bin/env python3
"""Assemble rendered clip frames into sprite strips for the companion.

Grid: 12 columns, cells 240x480 (frames are 480x960, LANCZOS downscale).
idle: 96 frames -> 8 rows. finger_gun: 48 frames -> 4 rows.
Also writes manifest.json beside the strips: clip freeze hashes, blend
sha256, frame counts — the spike's provenance for the rendered Lana.
"""
import hashlib
import json
import sys
from pathlib import Path

from PIL import Image

COLS, CW, CH = 12, 240, 480


def strip(frames_dir: Path, out: Path) -> int:
    frames = sorted(frames_dir.glob("f*.png"))
    assert frames, f"no frames in {frames_dir}"
    rows = (len(frames) + COLS - 1) // COLS
    sheet = Image.new("RGBA", (COLS * CW, rows * CH), (0, 0, 0, 0))
    for i, fp in enumerate(frames):
        im = Image.open(fp).resize((CW, CH), Image.LANCZOS)
        sheet.paste(im, ((i % COLS) * CW, (i // COLS) * CH))
    sheet.save(out)
    return len(frames)


def main() -> None:
    frames_root = Path(sys.argv[1])   # .../render/frames
    clips_dir = Path(sys.argv[2])     # frozen .clip.json files
    assets = Path(sys.argv[3])        # companion/assets
    blend = Path(sys.argv[4])
    assets.mkdir(parents=True, exist_ok=True)
    manifest = {"blend": str(blend),
                "blend_sha256": hashlib.sha256(blend.read_bytes()).hexdigest(),
                "cell": [CW, CH], "cols": COLS, "clips": {}}
    jobs = [("idle.t1", "idle_strip.png", "lana_companion_idle.t1.clip.json"),
            ("finger_gun.t1", "gun_strip.png", "lana_companion_finger_gun.t1.clip.json")]
    for clip_name, out_name, clip_file in jobs:
        n = strip(frames_root / clip_name, assets / out_name)
        doc = json.loads((clips_dir / clip_file).read_text())
        manifest["clips"][clip_name] = {
            "frames": n, "freeze_sha256": doc["freeze"]["sha256"],
            "rig": doc["rig"],
            "source": doc["name"]}
        print(f"{out_name}: {n} frames, freeze {doc['freeze']['sha256'][:12]}")
    (assets / "manifest.json").write_text(json.dumps(manifest, indent=1) + "\n")
    print("manifest written")


if __name__ == "__main__":
    main()
