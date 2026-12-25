"""Check the versions used by NSH, Cargo, the entry module and GitHub."""
import json
import os
import tomllib
from pathlib import Path

root = Path(__file__).resolve().parent.parent
manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
version = manifest["package"]["version"]
for path in (
    "nsh.json",
    "template/entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/oh-package.json5",
):
    if json.loads((root / path).read_text(encoding="utf-8"))["version"] != version:
        raise SystemExit(f"{path} must match Cargo.toml version {version}")
tag = os.environ.get("TAG")
if tag and tag != f"v{version}":
    raise SystemExit(f"Tag {tag} must match v{version}")
if os.environ.get("DRY_RUN") == "false":
    gpui = manifest["target"]['cfg(target_env = "ohos")']["dependencies"]["gpui"]
    if "git" in gpui or "path" in gpui or "version" not in gpui:
        raise SystemExit("Switch gpui-ohos to a published crates.io version before releasing")
print(version)
