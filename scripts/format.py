#!/usr/bin/env python3
"""Format owned sources with SDK formatters and standalone ktfmt; --check never rewrites sources."""

import argparse
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import urllib.request

from declaration_spacing import apply as space_declarations

ROOT = pathlib.Path(__file__).resolve().parents[1]
LANGUAGES = {"dart": {".dart"}, "kotlin": {".kt", ".kts"}, "swift": {".swift"}, "rust": {".rs"}}
EXCLUDED = {
    ".git", ".idea", ".vscode", ".dart_tool", ".gradle", ".kotlin", ".build",
    ".swiftpm", ".symlinks", ".plugin_symlinks", "build", "target", "Pods",
    "third_party", "ephemeral", "jniLibs", "Frameworks", "__pycache__",
}


def sources():
    result = {language: [] for language in LANGUAGES}
    for directory, children, names in os.walk(ROOT, followlinks=False):
        children[:] = sorted(name for name in children
                             if name not in EXCLUDED and not (pathlib.Path(directory) / name).is_symlink())
        for name in sorted(names):
            path = pathlib.Path(directory) / name
            if path.is_symlink() or name.endswith((".g.dart", ".freezed.dart")):
                continue
            for language, suffixes in LANGUAGES.items():
                if path.suffix not in suffixes:
                    continue
                header = "\n".join(path.read_text(encoding="utf-8").splitlines()[:10]).lower()
                if "generated" in header and ("do not edit" in header or "do not modify" in header):
                    break
                result[language].append(path)
                break
    return result


def run(command, **kwargs):
    return subprocess.run(list(map(str, command)), cwd=ROOT, check=True, **kwargs)


KTFMT_VERSION = "0.64"
KTFMT_SHA256 = "5b3d5286fd2defcc7dc8e28c21ddf156cc6b2d8682bdcd929ce4333e7a6201f2"
KTFMT_URL = (f"https://repo.maven.apache.org/maven2/com/facebook/ktfmt/{KTFMT_VERSION}/"
             f"ktfmt-{KTFMT_VERSION}-with-dependencies.jar")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def kotlin_formatter():
    configured = os.environ.get("KTFMT_JAR")
    cached = pathlib.Path(configured).expanduser() if configured else ROOT / "build/tools/ktfmt.jar"
    if cached.is_file() and digest(cached) == KTFMT_SHA256:
        return cached.resolve()
    if configured:
        raise RuntimeError(f"KTFMT_JAR must point to ktfmt {KTFMT_VERSION} with SHA-256 {KTFMT_SHA256}")
    cached.parent.mkdir(parents=True, exist_ok=True)
    print(f"Download ktfmt {KTFMT_VERSION} (one reusable JAR, SHA-256 verified)", flush=True)
    with tempfile.TemporaryDirectory(prefix=".ktfmt-", dir=cached.parent) as directory:
        downloaded = pathlib.Path(directory) / "ktfmt.jar"
        for attempt in range(3):
            try:
                url = os.environ.get("KTFMT_DOWNLOAD_URL", KTFMT_URL)
                with urllib.request.urlopen(url, timeout=30) as response, downloaded.open("wb") as output:
                    shutil.copyfileobj(response, output)
                break
            except OSError:
                if attempt == 2:
                    raise
        if digest(downloaded) != KTFMT_SHA256:
            raise RuntimeError("Downloaded ktfmt failed SHA-256 verification")
        # Keep a single version; partial downloads are removed on failure.
        downloaded.replace(cached)
    return cached.resolve()


def kotlin(files, check):
    java_home = os.environ.get("JAVA_HOME")
    java = str(pathlib.Path(java_home) / "bin/java") if java_home else shutil.which("java")
    if not java or not pathlib.Path(java).is_file():
        raise RuntimeError("Standalone ktfmt requires Java 17+ (JAVA_HOME or java on PATH)")
    run([java, "-jar", kotlin_formatter(), "--kotlinlang-style", "--do-not-remove-unused-imports",
         *(["--dry-run", "--set-exit-if-changed"] if check else []), *files])


def swift(files, check):
    command = ["swift", "format", "format", "--configuration", ROOT / ".swift-format",
               "--parallel", "--in-place"]
    if not check:
        run([*command, *files])
        return
    # Compare formatter output, rather than imposing additional lint rules.
    with tempfile.TemporaryDirectory(prefix="flex-swift-format-") as directory:
        copies = []
        for index, source in enumerate(files):
            copy = pathlib.Path(directory) / str(index) / source.name
            copy.parent.mkdir()
            shutil.copyfile(source, copy)
            copies.append(copy)
        run([*command, *copies])
        changed = [str(source.relative_to(ROOT)) for source, copy in zip(files, copies)
                   if source.read_bytes() != copy.read_bytes()]
        if changed:
            raise RuntimeError("Swift formatting required:\n" + "\n".join(changed))


def rust(files, check):
    run(["cargo", "fmt", "--all", *(["--", "--check"] if check else [])])
    # Cargo fmt does not visit standalone Android/benchmark fixtures.
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT))
    members = [pathlib.Path(p["manifest_path"]).parent for p in metadata["packages"]
               if p["id"] in metadata["workspace_members"]]
    standalone = [p for p in files if not any(p.is_relative_to(member) for member in members)]
    if standalone:
        run(["rustfmt", "--edition", metadata["packages"][0]["edition"],
             *(["--check"] if check else []), *standalone])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if formatting would change a source file")
    parser.add_argument("--language", action="append", choices=LANGUAGES,
                        help="limit to a language; repeatable (default: all four)")
    args = parser.parse_args()
    files = sources()
    for language in dict.fromkeys(args.language or LANGUAGES):
        selected = files[language]
        if not selected:
            continue
        print(f"{'Check' if args.check else 'Format'} {language}: {len(selected)} files", flush=True)
        if language == "rust":
            rust(selected, args.check)
        elif language == "dart":
            run(["dart", "format", *(["--output=none", "--set-exit-if-changed"] if args.check else []), *selected])
        elif language == "swift":
            swift(selected, args.check)
        else:
            kotlin(selected, args.check)
        if language in {"dart", "swift", "rust"}:
            changed = space_declarations(selected, language, args.check)
            if changed:
                # The final saved result still passes the official formatter.
                if language == "dart":
                    run(["dart", "format", *selected])
                elif language == "swift":
                    swift(selected, False)
                else:
                    rust(selected, False)
                space_declarations(selected, language, True)
    print("FORMAT_CHECK_PASS" if args.check else "FORMAT_PASS", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"Formatting failed: {error}", file=sys.stderr)
        sys.exit(1)
