"""Use the same cycle policy as Maven against Cargo path dependencies."""
import tomllib

POLICY = "../java/policy"
RULE = "build.no_cycles"


def finding(crate, key, line):
    return f"source/crates/{crate}/Cargo.toml#dependencies/{key}", line


def snapshot(rev, files, subjects, edit, *sites):
    return {
        "rev": rev, "files": files, "subjects": subjects, "edited_subjects": subjects + 1,
        "edit": edit, "additional_hits": [finding(*site) for site in sites],
    }


FIXTURE = snapshot(None, 3, 1, ("api", "cli", 6), ("cli", "wire", 6))
PROJECTS = {
    "rust-lang/cargo": snapshot(
        "f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b", 660, 33,
        ("cargo-util", "cargo-util-config", 11),
        ("cargo-util-config", "cargo-util", 16),
        ("cargo-util-config", "cargo-util-terminal", 18),
        ("cargo-util-terminal", "cargo-util", 17),
    ),
    "astral-sh/ruff": snapshot(
        "77fde8a7b75657f4f406f9576d02bc00b9391637", 58, 325,
        ("ruff_text_size", "ruff_source_file", 14),
        ("ruff_source_file", "ruff_text_size", 16),
    ),
}


def include(case, path):
    return path.split("/")[-1] == "Cargo.toml"


def mutate(case, source):
    crate, target, line = case["edit"]
    manifest = source / "crates" / crate / "Cargo.toml"
    raw = manifest.read_bytes()
    lines = raw.splitlines(keepends=True)
    expected = tomllib.loads(raw.decode("utf-8-sig"))
    if lines[line - 2].strip() != b"[dependencies]" or target in expected["dependencies"]:
        raise AssertionError(f"Expected to add one dependency to {manifest}")
    relative = f"../{target}"
    lines.insert(line - 1, f'{target} = {{ path = "{relative}" }}\n'.encode())
    edited = b"".join(lines)
    expected["dependencies"][target] = {"path": relative}
    if tomllib.loads(edited.decode("utf-8-sig")) != expected:
        raise AssertionError(f"Unexpected change in {manifest}")
    manifest.write_bytes(edited)
    return finding(crate, target, line)
