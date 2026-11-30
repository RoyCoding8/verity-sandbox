import json
from pathlib import Path
import sys
import tomllib


manifest, *targets = sys.argv[1:]
with open(manifest, "rb") as stream:
    config = tomllib.load(stream)
if "package" not in config:
    sys.exit("Cargo test checks require a package manifest")

root = Path(manifest).parent
paths = []
for target in targets:
    if target == "lib":
        entry = config.get("lib", {})
        defaults = ["src/lib.rs"]
    else:
        name = target.removeprefix("test:")
        entries = [entry for entry in config.get("test", []) if entry.get("name") == name]
        if len(entries) > 1:
            sys.exit(f"ambiguous test target: {target}")
        entry = entries[0] if entries else {}
        defaults = [f"tests/{name}.rs", f"tests/{name}/main.rs"]
    if entry.get("harness", True) is not True:
        sys.exit(f"custom Cargo test harness is unsupported: {target}")
    paths.append(next((path for path in ([entry["path"]] if "path" in entry else defaults)
                       if (root / path).is_file()), None))
print(json.dumps([config["package"]["name"], paths]))
