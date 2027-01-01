"""Pinned test trees and one real declaration to rename in each."""
from pathlib import PurePosixPath

RULE = "tests.unique_names"


def finding(path, name, line):
    return f"source/{path}:{name}:{line}", line


def sample(rev, root, files, subjects, edit, *, nested=False, findings=()):
    return {
        "rev": rev, "root": root, "nested": nested, "files": files,
        "subjects": subjects, "edited_subjects": subjects, "edit": edit,
        "findings": [finding(*hit) for hit in findings],
    }


# Each edit names the file, line, original function and earlier qualified name.
FIXTURE = sample(None, ".", 1, 3, ("test_cart.py", 8, "test_total", "TestCart.test_empty"))
PROJECTS = {
    "django/django": sample(
        "9e7cc2b628fe8fd3895986af9b7fc9525034c1b0", "tests", 1255, 16328,
        ("tests/defer/tests.py", 40, "test_only", "DeferTests.test_defer"),
    ),
    "pandas-dev/pandas": sample(
        "2cc37625532045f4ac55b27176454bbbc9baf213", "pandas/tests", 1061, 17907,
        ("pandas/tests/reshape/test_cut.py", 49, "test_right", "test_bins"),
    ),
    "python/cpython": sample(
        "55fee9cf216abe4ec0d1139f94b1930fbd0c7644", "Lib/test", 764, 23927,
        ("Lib/test/test_bool.py", 31, "test_int", "BoolTest.test_str"),
        findings=[
            ("Lib/test/test_dataclasses/__init__.py",
             "TestSlots.test_dataclass_derived_generic_from_slotted_base", 3569),
        ],
    ),
    "scikit-learn/scikit-learn": sample(
        "5194440b5d41e73ff436c45e35aa1476223f753c", "sklearn", 295, 5059,
        ("sklearn/tests/test_base.py", 252, "test_str", "test_repr"), nested=True,
    ),
    "pytest-dev/pytest": sample(
        "8d99211f0ce3927eb7ee579f7b4f969da06dc787", "testing", 111, 2249,
        ("testing/test_scope.py", 26, "test_next_higher", "test_next_lower"),
    ),
    "matplotlib/matplotlib": sample(
        "8b8272945441b74d5dd7b5815c88a49608b8926d", "lib/matplotlib/tests", 93, 2687,
        ("lib/matplotlib/tests/test_pyplot.py", 104, "test_ion", "test_ioff"),
    ),
    "scipy/scipy": sample(
        "4d3dcc103612a2edaec7069638b7f8d0d75cab8b", "scipy", 369, 10959,
        ("scipy/sparse/tests/test_dok.py", 43, "test_copy", "test_clear"), nested=True,
    ),
    "pytorch/pytorch": sample(
        "e2d141dbde55c2a4370fac5165b0561b6af4798b", "test", 937, 24614,
        ("test/test_nn.py", 448, "test_repr", "TestNN.test_dir"),
        findings=[
            ("test/dynamo/test_functions.py", "FunctionTests.test_dict_copy", 1564),
            ("test/dynamo/test_functions.py", "DefaultsTests.test_is_mutated_tensor_tensor", 4263),
            ("test/export/test_export.py",
             "TestExport.test_subclass_nested_attr_access_const_metadata_not_top_level", 2137),
        ],
    ),
    "home-assistant/core": sample(
        "7aa6c8b941008047221be8ef39d772858cb6061d", "tests", 5307, 29445,
        ("tests/util/test_dt.py", 59, "test_now", "test_utcnow"),
    ),
    "numpy/numpy": sample(
        "0532af47d6a815298b7841de00bdbc547104b237", "numpy", 206, 6845,
        ("numpy/tests/test_matlib.py", 18, "test_zeros", "test_ones"), nested=True,
    ),
}


def include(case, path):
    file = PurePosixPath(path)
    return (file.is_relative_to(case["root"])
            and (not case["nested"] or "tests" in file.parts)
            and (file.match("test_*.py") or file.name in {"tests.py", "__init__.py"}))


def mutate(case, source):
    path, line, old, qualified = case["edit"]
    file = source / path
    lines = file.read_bytes().splitlines(keepends=True)
    token = f"def {old}(".encode()
    if lines[line - 1].count(token) != 1:
        raise AssertionError(f"Expected {old} at {path}:{line}")
    name = qualified.split(".")[-1]
    lines[line - 1] = lines[line - 1].replace(token, f"def {name}(".encode())
    file.write_bytes(b"".join(lines))
    return finding(path, qualified, line)
