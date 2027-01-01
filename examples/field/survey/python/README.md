# Keep Python tests discoverable

A second `def test_save` in a class replaces the first binding, even when the
bodies test different behavior. [unittest enumerates the resulting class
attributes](https://github.com/python/cpython/blob/55fee9cf216abe4ec0d1139f94b1930fbd0c7644/Lib/unittest/loader.py#L210-L226)
and [pytest walks namespace dictionaries](https://github.com/pytest-dev/pytest/blob/8d99211f0ce3927eb7ee579f7b4f969da06dc787/src/_pytest/python.py#L390-L424).
Both can miss the earlier case.

The [rule](policy/rules/unique_names.siv) rejects a second `test_*` function
directly in the same module or class body. Repeating a name in another
class or file is fine. The [extractor](extractor/extract.py) parses each
file with Python's `ast`, without importing it. It emits all direct functions
and a `redefines` edge to the preceding definition of that name in the
same body. The rule owns the prefix, so changing the discovery convention
requires no new extraction logic.

## Reproduce

Use the [source CLI](../../README.md#select-the-source-cli), Python 3.12
and Z3. Run these commands from the SIV repository root.

```sh
python3 examples/field/survey/run.py python
siv --project examples/field/survey/python test --integration
python3 examples/field/survey/run.py python --repo python/cpython
python3 examples/field/survey/run.py python --all --json
```

The first two commands work offline. The [fixture](fixture/test_cart.py)
starts with three tests. Both classes can define `test_empty`. Renaming
`TestCart.test_total` to `test_empty` leaves only two discoverable tests.
Both still pass under `unittest`. SIV flags the collision at line 8.

The integration cases cover a name defined three times, an async
replacement, independent class bodies, a helper with a similar name
and a file with zero selected tests.

## Pinned evidence

The online runs use [these commits and exact expectations](case.py).
Each link points to a declaration the driver renames in a temporary copy.
Selection includes `test_*.py`, `tests.py` and `__init__.py` recursively under
each root. Here `**` means zero or more directories. Subjects count source
definitions starting with `test_`, including overwritten definitions.

| Release | Root | Files | Subjects | Existing findings | Edit |
|---|---|---:|---:|---:|---|
| [Django 5.2](https://github.com/django/django/blob/9e7cc2b628fe8fd3895986af9b7fc9525034c1b0/tests/defer/tests.py#L40) | `tests` | 1,255 | 16,328 | 0 | `test_only` → `test_defer` |
| [pandas 2.3.0](https://github.com/pandas-dev/pandas/blob/2cc37625532045f4ac55b27176454bbbc9baf213/pandas/tests/reshape/test_cut.py#L49) | `pandas/tests` | 1,061 | 17,907 | 0 | `test_right` → `test_bins` |
| [CPython 3.12.11](https://github.com/python/cpython/blob/55fee9cf216abe4ec0d1139f94b1930fbd0c7644/Lib/test/test_bool.py#L31) | `Lib/test` | 764 | 23,927 | 1 | `test_int` → `test_str` |
| [scikit-learn 1.7.0](https://github.com/scikit-learn/scikit-learn/blob/5194440b5d41e73ff436c45e35aa1476223f753c/sklearn/tests/test_base.py#L252) | `sklearn/**/tests` | 295 | 5,059 | 0 | `test_str` → `test_repr` |
| [pytest 8.4.1](https://github.com/pytest-dev/pytest/blob/8d99211f0ce3927eb7ee579f7b4f969da06dc787/testing/test_scope.py#L26) | `testing` | 111 | 2,249 | 0 | `test_next_higher` → `test_next_lower` |
| [Matplotlib 3.10.3](https://github.com/matplotlib/matplotlib/blob/8b8272945441b74d5dd7b5815c88a49608b8926d/lib/matplotlib/tests/test_pyplot.py#L104) | `lib/matplotlib/tests` | 93 | 2,687 | 0 | `test_ion` → `test_ioff` |
| [SciPy 1.16.0](https://github.com/scipy/scipy/blob/4d3dcc103612a2edaec7069638b7f8d0d75cab8b/scipy/sparse/tests/test_dok.py#L43) | `scipy/**/tests` | 369 | 10,959 | 0 | `test_copy` → `test_clear` |
| [PyTorch 2.7.1](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/test_nn.py#L448) | `test` | 937 | 24,614 | 3 | `test_repr` → `test_dir` |
| [Home Assistant 2025.6.0](https://github.com/home-assistant/core/blob/7aa6c8b941008047221be8ef39d772858cb6061d/tests/util/test_dt.py#L59) | `tests` | 5,307 | 29,445 | 0 | `test_now` → `test_utcnow` |
| [NumPy 2.3.0](https://github.com/numpy/numpy/blob/0532af47d6a815298b7841de00bdbc547104b237/numpy/tests/test_matlib.py#L18) | `numpy/**/tests` | 206 | 6,845 | 0 | `test_zeros` → `test_ones` |
| **Total** | | **10,398** | **140,020** | **4** | |

The CPython and PyTorch releases already fail the example policy. The
driver keeps those findings visible. Every edit must add exactly one new
finding without changing the subject count. Restoring the original bytes
must restore the original verdict. Across all ten runs, the warm check
re-extracted zero files. Each edit and restoration re-extracted one. A
full uncached run agreed with each edited result.

* [CPython, lines 3543 and 3569](https://github.com/python/cpython/blob/55fee9cf216abe4ec0d1139f94b1930fbd0c7644/Lib/test/test_dataclasses/__init__.py#L3543-L3594).
  `TestSlots` uses one method name for a slotted base and a base that
  already supplies a weak reference slot.
* [PyTorch, lines 691 and 1564](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/dynamo/test_functions.py#L691-L1564).
  `FunctionTests.test_dict_copy` covers construction and copying.
  [The decorator](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/dynamo/test_functions.py#L93-L107)
  returns a wrapper for each body.
* [PyTorch, lines 4235 and 4263](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/dynamo/test_functions.py#L4235-L4272).
  `DefaultsTests.test_is_mutated_tensor_tensor` reverses the operands of
  `is` and changes the input shape.
* [PyTorch, lines 2097 and 2137](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/export/test_export.py#L2097-L2175).
  `TestExport` uses one name for two nested tensor layouts.
  [Both decorators](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/export/testing.py#L311-L318)
  tag and return the function.

In a separate check on temporary copies, we suffixed the four later
definitions above with `_weakref_slot`, `_ordered_dict`, `_reversed` and
`_two_tensor`, respectively. Both trees then passed with unchanged
subject counts, with and without caching. Restoring the names brought
back all four findings.

## Would a linter catch this?

Yes, with the right configuration. Ruff 0.17.1 reported the same
collision as SIV at line 8 in the modified local example. We also
compared the three unmodified upstream files with findings, using
Ruff's F811 check for a redefinition of an unused name.

| File in the selected release | SIV lines | Ruff F811 lines | F811 ignoring suppressions |
|---|---|---|---|
| CPython `test_dataclasses/__init__.py` | 3569 | 777, 3569, 4710 | 777, 3569, 4710 |
| PyTorch `dynamo/test_functions.py` | 1564, 4263 | None | 1564, 4263 |
| PyTorch `export/test_export.py` | 2137 | None | 117, 1591, 1814, 2137 |

One PyTorch file [suppresses F811](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/dynamo/test_functions.py#L2).
The other has a [file-wide suppression](https://github.com/pytorch/pytorch/blob/e2d141dbde55c2a4370fac5165b0561b6af4798b/test/export/test_export.py#L2-L3).
To repeat the comparison from the root of the pinned PyTorch snapshot,
run the following commands with Ruff installed. The second exits 1.

```sh
ruff check --no-cache --isolated --select F811 --stdin-filename test_case.py - < test/dynamo/test_functions.py
ruff check --no-cache --isolated --select F811 --ignore-noqa --stdin-filename test_case.py - < test/dynamo/test_functions.py
```

With suppressions ignored, F811 included **all four** SIV locations
plus five more. The checks have different scope. The SIV rule asks
specifically about test definitions and has its own exception policy.
A team that already enforces this convention with its linter can skip
this rule. A team that needs control over test names independently of
broader file-level suppressions has a reason to consider it. These
three files give no estimate of either tool's overall accuracy.

## Limits

These observations concern the pinned snapshots. The driver never runs
upstream tests. Collection counts can differ because of parameterization,
inheritance, custom decorators or deliberate rebinding. The extractor
includes direct `def` and `async def` statements in modules and top-level
classes. It omits nested scopes, conditional definitions, assignments and
generated names. IDs include path, qualified name and line, so moving a
definition changes its identity. [Repair guide](policy/docs/unique_names.md).
