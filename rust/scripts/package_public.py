"""Assemble only the verified Windows binaries, notices, and covered source files."""
import argparse
import hashlib
import json
import os
import re
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path
import tomllib

ROOT = Path(__file__).resolve().parents[2]
VERSION = tomllib.loads((ROOT / "rust/Cargo.toml").read_text("utf8"))["workspace"]["package"]["version"]
SLUG = f"shizhen-v{VERSION}-windows-x64"
SDK = "86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5"
THIRD = ROOT / "third-party"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def require(test, reason):
    if not test:
        raise ValueError(reason)


def notices():
    manifest = ROOT / "rust/Cargo.toml"
    lock = tomllib.loads(manifest.with_name("Cargo.lock").read_text("utf8"))
    hashes = {(p["name"], p["version"]): p["checksum"] for p in lock["package"] if "checksum" in p}
    data = subprocess.check_output([
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--filter-platform", "x86_64-pc-windows-gnu", "--manifest-path", str(manifest),
        "--features", "shizhen-desktop/custom-protocol",
    ])
    packages = json.loads(data)["packages"]
    texts = {}
    index = []
    sources = {}
    for p in sorted(packages, key=lambda x: (x["name"], x["version"])):
        if not p["source"]:
            continue
        name, ver = p["name"], p["version"]
        stem = f"{name}-{ver}"
        registry = Path(p["manifest_path"]).parent
        crate = registry.parents[2] / "cache" / registry.parent.name / (stem + ".crate")
        checksum = hashes[name, ver]
        require(sha(crate.read_bytes()) == checksum, stem + " archive hash failed")
        lic = p["license"]
        require(lic, "Check licensing for " + stem)
        entry = dict(name=name, version=ver, license=lic, sha256=checksum,
                     source=f"https://static.crates.io/crates/{name}/{stem}.crate",
                     notices=[])
        if "MPL-2.0" in lic:
            entry["included_source"] = "sources/" + crate.name
            sources[entry["included_source"]] = crate.read_bytes()
        def add(label, raw):
            key = sha(raw)
            texts.setdefault(key, [[], raw.decode("utf8", errors="replace")])[0].append(stem + "/" + label)
            entry["notices"].append(key)

        with tarfile.open(crate, "r:gz") as archive:
            for member in archive:
                if not member.isfile():
                    continue
                rel = member.name.split("/", 1)[-1]
                if (re.match(r"^(licen[cs]e|notice|copyright|copying|unlicense|authors)([._-]|$)",
                             Path(rel).name, re.I) or rel == p.get("license_file")):
                    add(rel, archive.extractfile(member).read())
        if not entry["notices"]:
            if lic == "MPL-2.0":
                alt = "MPL-2.0.txt"
            elif name == "alloc-stdlib":
                alt = "alloc-stdlib-BSD.txt"
            elif name == "tauri-plugin":
                alt = "tauri-plugin-MIT.txt"
            elif name in ("webview2-com", "webview2-com-macros", "webview2-com-sys"):
                alt = "webview2-rs-MIT.txt"
            else:
                raise ValueError("Missing notice for " + stem)
            add(alt, (THIRD / alt).read_bytes())
        index.append(entry)
    require(len(index) > 0 and len(sources) > 0, "Incomplete dependency graph")
    all_text = ["Shizhen / Rust dependency notices. Includes build-time dependencies.\n"]
    for key, (labels, text) in sorted(texts.items()):
        all_text.append("\n" + "=" * 72 + "\n" + key + "\n" + "\n".join(labels) + "\n\n" + text)
    print(len(index), "Rust packages,", len(sources), "MPL source archives,", len(texts), "notice texts")
    return {
        "licenses/Rust-dependencies.txt": "\n".join(all_text).encode(),
        "licenses/components.json": json.dumps(index, indent=2).encode(),
        **sources,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    out = parser.parse_args().output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    target = Path(os.getenv("CARGO_TARGET_DIR") or Path(os.environ["LOCALAPPDATA"]) / "shizhen-public-target")
    release = target / "release"
    files = {dest: src.read_bytes() for dest, src in {
        "拾帧.exe": release / "shizhen.exe",
        "shizhen-cli.exe": release / "shizhen-cli.exe",
        "WebView2Loader.dll": release / "WebView2Loader.dll",
        "LICENSE": ROOT / "LICENSE",
        "THIRD-PARTY.md": ROOT / "THIRD-PARTY.md",
        "SKILL.md": ROOT / "rust/crates/shizhen-cli/SKILL.md",
        "ENGINE-SETUP.txt": ROOT / "docs/ENGINE-SETUP.txt",
        "engines.json": ROOT / "rust/crates/shizhen-engine/engines.json",
    }.items()}
    require(sha(files["WebView2Loader.dll"]) == SDK, "Review WebView2 SDK and notices first")
    for p in THIRD.glob("*.txt"):
        files["licenses/" + p.name] = p.read_bytes()
    for part in ("LICENSE", "NOTICE"):
        require(f"licenses/WebView2-1.0.3800.47-{part}.txt" in files, "Missing SDK notice")
    rust = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()) / "share/doc/rust"
    for p in [rust / "COPYRIGHT-library.html", *sorted((rust / "licenses").glob("*.txt"))]:
        files["licenses/rust/" + p.relative_to(rust).as_posix()] = p.read_bytes()
    files.update(notices())
    for name, data in files.items():
        for encoding in ("utf8", "utf-16-le"):
            require(os.environ["USERPROFILE"].lower().encode(encoding) not in data.lower(),
                    f"Personal build path in {name}")
    files["SHA256SUMS.txt"] = "".join(f"{sha(data)}  {name}\n" for name, data in sorted(files.items())).encode()
    dest = out / (SLUG + ".zip")
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        temp = Path(tmp) / dest.name
        with zipfile.ZipFile(temp, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for key, data in sorted(files.items()):
                z.writestr(zipfile.ZipInfo(SLUG + "/" + key), data, compress_type=zipfile.ZIP_DEFLATED)
        with zipfile.ZipFile(temp) as z:
            require(z.testzip() is None, "ZIP integrity check failed")
        temp.replace(dest)
    digest = sha(dest.read_bytes())
    (out / (dest.name + ".sha256")).write_text(digest + "  " + dest.name + "\n", encoding="ascii")
    changes = (ROOT / "CHANGELOG.md").read_text("utf8").split("\n## ", 2)[1]
    require(changes.startswith(f"v{VERSION} "), "Add release notes to CHANGELOG.md first")
    manifest = {
        "tag_name": f"v{VERSION}", "draft": False, "prerelease": False,
        "body": changes.split("\n", 1)[1].strip(),
        "assets": [{"name": dest.name, "size": dest.stat().st_size, "digest": "sha256:" + digest}],
    }
    (out / "update.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
                                      encoding="utf8", newline="\n")
    print(dest.name, dest.stat().st_size, digest)


if __name__ == "__main__":
    main()
