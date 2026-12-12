"""Compare the welcome screen and six web-renderer Settings pages with GPUI in dark and light modes.

Run after building both debug binaries. Requires the web workspace dependencies,
Playwright Chromium, tools/visual-requirements.txt and tools/ui_capture.sh dependencies.
The reference renders original components in a synthetic route shell. It
does not exercise Electron's window, provider sessions or the underlying chat.
"""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

from visual_parity import compare, load_png

TOOLS = Path(__file__).resolve().parent
WEB = TOOLS.parents[2] / "apps/web"
COMPONENTS = WEB / "src/components/settings"
PAGES = ("general", "appearance", "keybindings", "chat", "diffs", "threads", "live-home")
CASES = [(page, theme) for page in PAGES for theme in ("dark", "light")]


def references(output):
    # Vitest resolves the project's transforms and relative imports here.
    with tempfile.NamedTemporaryFile(
        dir=COMPONENTS, prefix="NativeCompare", suffix=".browser.test.tsx", mode="w"
    ) as fixture:
        source = Path(fixture.name)
        prefix = source.name.split(".")[0] + "-"
        template = (TOOLS / "settings_reference.tsx.in").read_text()
        fixture.write(template.replace("t3ref-", prefix))
        fixture.flush()
        images = {f"{page}-{theme}.png": COMPONENTS / f"{prefix}{page}-{theme}.png"
                  for page, theme in CASES}
        try:
            subprocess.run(["vp", "test", "run", str(source.relative_to(WEB))],
                           cwd=WEB, check=True)
            for name, image in images.items():
                shutil.copyfile(image, output / f"web-{name}")
        finally:
            for image in images.values():
                image.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--reuse-web", action="store_true")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if not args.reuse_web:
        references(output)
    results = {}
    for page, theme in CASES:
        name = f"{page}-{theme}"
        target = output / f"gpui-{name}.png"
        subprocess.run(["bash", str(TOOLS / "ui_shot.sh"), page if page == "live-home" else f"settings-{page}",
                        str(target), "--theme", theme], check=True)
        results[name] = compare(load_png(output / f"web-{name}.png"), load_png(target))
        print(name, results[name]["ssim"], flush=True)
    (output / "settings.json").write_text(json.dumps(results, indent=2) + "\n")
    return int(not all(result["pass"] for result in results.values()))


if __name__ == "__main__":
    raise SystemExit(main())
