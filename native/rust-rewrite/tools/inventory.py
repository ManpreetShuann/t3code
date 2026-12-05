"""Generate a baseline index; entries are not claims of feature parity."""
import json
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
ROOT = HERE.parents[1]
SOURCE = ROOT / "packages" / "contracts" / "src"


def inventory():
    rpc = (SOURCE / "rpc.ts").read_text().split("export const WS_METHODS = {", 1)[1]
    methods = rpc.split("} as const;", 1)[0]
    http = (SOURCE / "environmentHttp.ts").read_text()
    endpoints = re.findall(
        r'HttpApiEndpoint\.(get|post|put|patch|delete)\(\s*"([^"]+)"\s*,\s*"([^"]+)"',
        http,
    )
    return {
        "baseline_commit": "02d727552763da9f5440b9c96271f8152dae2454",
        "websocket_methods": sorted(set(re.findall(r'\w+:\s*"([^"]+)"', methods))),
        "literal_http_contracts": sorted(
            {(method.upper(), path, name) for method, name, path in endpoints}
        ),
        "desktop_renderer_route_files": sorted(
            file.name for file in (ROOT / "apps/web/src/routes").glob("*.tsx")
        ),
        "provider_package_dirs": sorted(
            path.name for path in (ROOT / "packages").glob("provider-*") if path.is_dir()
        ),
    }


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    target = HERE / "baseline-inventory.json"
    result = json.dumps(inventory(), indent=2) + "\n"
    if args.check:
        if result != target.read_text():
            raise SystemExit("Parity inventory changed; review and regenerate it.")
    else:
        target.write_text(result)
