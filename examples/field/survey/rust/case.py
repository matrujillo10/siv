"""The regression drops a member's complete lint declaration in a disposable copy."""
import tomllib

RULE = "cargo.workspace_lints"


def snapshot(rev, files, members, manifest, findings=()):
    return {
        "rev": rev, "files": files, "subjects": members, "edited_subjects": members,
        "manifest": manifest, "findings": list(findings),
    }


FIXTURE = snapshot(None, 3, 2, "crates/store/Cargo.toml")

# These examples are workspace members. Preserve every original finding on replay.
RERUN_EXAMPLES = """
animated_urdf blueprint blueprint_stocks clock custom_callback custom_importer
custom_store_subscriber custom_view custom_visualizer dataframe_query dna
extend_viewer_ui external_importer graph_lattice incremental_logging lenses
log_file minimal minimal_options minimal_serve objectron ply_stl_tetrahedrons
raw_mesh shared_recording spawn_viewer state_timeline stdio template viewer_callbacks
""".split()

PROJECTS = {
    "apache/datafusion": snapshot(
        "d3c357d36c0d046d6e5f10c73ae9fb518bf86a46", 52, 51, "datafusion/core/Cargo.toml"),
    "astral-sh/ruff": snapshot(
        "77fde8a7b75657f4f406f9576d02bc00b9391637", 58, 56, "crates/ruff_linter/Cargo.toml"),
    "astral-sh/uv": snapshot(
        "26bb5c78b06c26b55bf29f766eeb5ab703ad0f1d", 94, 91, "crates/uv/Cargo.toml"),
    "bevyengine/bevy": snapshot(
        "b75b68ad83f3418e1d5d8055312f72b01b346c1e", 104, 89, "crates/bevy_ecs/Cargo.toml"),
    "rerun-io/rerun": snapshot(
        "5283a98b9479931e5fe5038394fc71a1202e1867", 176, 174, "crates/top/rerun/Cargo.toml",
        [(f"source/examples/rust/{name}/Cargo.toml", 1) for name in RERUN_EXAMPLES]),
    "rust-lang/cargo": snapshot(
        "f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b", 660, 28, "Cargo.toml"),
    "rust-lang/rust-analyzer": snapshot(
        "fbe7817207cf3e3163db4a1255bd5fad30cf91bd", 51, 46, "crates/rust-analyzer/Cargo.toml"),
    "tokio-rs/tokio": snapshot(
        "a5f315c9d0f1b2ab1e382e5db2bcfbf680f964b7", 13, 10, "tokio/Cargo.toml"),
    "zed-industries/zed": snapshot(
        "a83ce67129ca2ba66addf5f5707cd2aa775f9f5b", 256, 248, "crates/zed/Cargo.toml"),
}


def include(case, path):
    return path.split("/")[-1] == "Cargo.toml"


def mutate(case, source):
    path = source / case["manifest"]
    original = path.read_bytes()
    eol = b"\r\n" if b"\r\n" in original else b"\n"
    block = eol.join((b"[lints]", b"workspace = true", b""))
    edited = original.replace(block, b"")
    expected = tomllib.loads(original.decode("utf-8-sig"))
    if (original.count(block) != 1 or expected.pop("lints") != {"workspace": True}
            or tomllib.loads(edited.decode("utf-8-sig")) != expected):
        raise AssertionError(f"Expected to remove only lint inheritance from {path}")
    path.write_bytes(edited)
    return f"source/{case['manifest']}", 1
