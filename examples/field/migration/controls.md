# What the 45 checks covered

These are public descriptions of the private pilot's control families. Each row
represents one original gate check. The counts refer to that workload. The linked
rules in the [runnable example](README.md) demonstrate selected parts using new
data, names and code.

- **Rules** counts active SIV rules. A single check could cover several obligations.
- **Accept** and **Reject** count the 523 comparison cases by decision. A single
  case could trigger several rules.
- **Revisited** counts initial aborts. The team repaired 88 inputs in separate
  copies and corrected one producer. These cases already count under Accept or Reject.
- **Differences** counts rejected cases where location or message grouping still
  differed. A decision can agree while its evidence changes.

| Area | Checks | Rules | Accept | Reject | Revisited | Differences |
|---|---:|---:|---:|---:|---:|---:|
| Application architecture and operations | 9 | 72 | 74 | 123 | 47 | 6 |
| Data and migrations | 9 | 70 | 26 | 66 | 12 | 8 |
| User interface and design system | 12 | 28 | 42 | 68 | 4 | 1 |
| Interface contracts and documentation | 7 | 23 | 22 | 31 | 0 | 1 |
| Test infrastructure and change budgets | 8 | 17 | 36 | 35 | 26 | 1 |
| **Total** | 45 | 210 | 200 | 323 | 89 | 17 |

## Application architecture and operations

| Decision | Rules | Accept | Reject | Revisited | Differences |
|---|---:|---:|---:|---:|---:|
| Keep imports and file placement within each layer | 23 | 15 | 31 | 9 | 0 |
| Declare timeouts on outbound clients | 2 | 4 | 3 | 0 | 0 |
| Follow the application logging contract | 11 | 8 | 10 | 13 | 0 |
| [Move repeated reads out of loops](policy/rules/reads.siv) | 2 | 11 | 27 | 1 | 0 |
| [Coordinate job, lease and deployment deadlines](policy/rules/deadlines.siv) | 7 | 3 | 5 | 0 | 0 |
| Keep module ownership and dependency edges consistent with the registry | 9 | 6 | 10 | 0 | 4 |
| Keep session access out of service code | 1 | 3 | 3 | 6 | 0 |
| Keep process state out of request handling | 7 | 4 | 5 | 0 | 0 |
| Give the unit of work sole responsibility for transaction boundaries | 10 | 20 | 29 | 18 | 2 |

## Data and migrations

| Decision | Rules | Accept | Reject | Revisited | Differences |
|---|---:|---:|---:|---:|---:|
| Keep a single migration head and a matching revision marker | 8 | 6 | 20 | 0 | 6 |
| [Check ownership keys independently of optional values](policy/rules/albums.siv) | 6 | 2 | 5 | 0 | 1 |
| Require table documentation and supported data types | 10 | 2 | 4 | 0 | 0 |
| Check primary keys, references, indexes and uniqueness | 10 | 2 | 6 | 0 | 0 |
| Check migration dependencies and schema transitions | 4 | 2 | 4 | 0 | 0 |
| Enforce consistent names across database objects | 8 | 2 | 4 | 0 | 1 |
| Limit physical deletion to designated repositories | 3 | 5 | 7 | 12 | 0 |
| Check the declared execution contract of database routines | 7 | 3 | 9 | 0 | 0 |
| Require audit fields and valid lifecycle intervals | 14 | 2 | 7 | 0 | 0 |

## User interface and design system

| Decision | Rules | Accept | Reject | Revisited | Differences |
|---|---:|---:|---:|---:|---:|
| Distinguish repeated elements in lists | 1 | 3 | 4 | 0 | 0 |
| Exercise interactive design system components | 3 | 3 | 3 | 0 | 0 |
| Keep the public component catalog current | 2 | 4 | 12 | 0 | 0 |
| Prevent growth in duplicated code | 1 | 3 | 2 | 0 | 0 |
| Use the declared file types and size limits | 2 | 2 | 2 | 0 | 0 |
| Check mechanical layout and interaction conventions | 7 | 5 | 8 | 3 | 0 |
| [Match components to tests, stories and variants](policy/rules/companions.siv) | 3 | 4 | 6 | 0 | 0 |
| Compare new components with existing implementations | 2 | 5 | 3 | 0 | 0 |
| Load list data outside individual rows | 1 | 3 | 12 | 0 | 0 |
| Keep generated design tokens current | 1 | 3 | 4 | 0 | 1 |
| Declare one component with the expected name per file | 4 | 4 | 7 | 0 | 0 |
| Route styling choices through the variant system | 1 | 3 | 5 | 1 | 0 |

## Interface contracts and documentation

| Decision | Rules | Accept | Reject | Revisited | Differences |
|---|---:|---:|---:|---:|---:|
| Associate each published operation with usage metadata | 6 | 3 | 7 | 0 | 0 |
| [Match each feature module to its guide](changes/README.md) | 6 | 3 | 6 | 0 | 1 |
| Update the guide after substantial screen changes | 1 | 7 | 1 | 0 | 0 |
| Keep the generated rule index current | 1 | 2 | 5 | 0 | 0 |
| Require explicit route metadata | 3 | 2 | 4 | 0 | 0 |
| Match operation costs across interfaces | 5 | 2 | 3 | 0 | 0 |
| Limit the project manifest to project and dependency declarations | 1 | 3 | 5 | 0 | 0 |

## Test infrastructure and change budgets

| Decision | Rules | Accept | Reject | Revisited | Differences |
|---|---:|---:|---:|---:|---:|
| Maintain an assertion floor | 1 | 3 | 6 | 0 | 0 |
| Bound the average complexity of added or changed code | 2 | 6 | 7 | 0 | 0 |
| [Prevent growth in inline suppressions](changes/README.md) | 2 | 4 | 2 | 0 | 0 |
| Use the supported migration setup in tests | 1 | 3 | 2 | 0 | 0 |
| Reuse test infrastructure across calls | 1 | 3 | 2 | 5 | 0 |
| Keep tests in the corresponding feature module | 5 | 5 | 7 | 0 | 0 |
| Use the appropriate database fixture for rollback-only tests | 1 | 6 | 2 | 8 | 0 |
| Use time zone aware clocks in tests | 4 | 6 | 7 | 13 | 1 |

## How to interpret the split

The original gate had 36 strict checks, eight budgets that could only shrink,
and one lower bound. The largest single check expanded to 23 separately
testable obligations. Only one active rule needed a baseline on the measured
tree. The other 209 rules passed after applying exceptions. In 21 of those,
the rule had no applicable entities or tuples.

For example, one component check required a test, a story and coverage of all
declared variants. The public example checks the first two paths. It cannot
establish that a story exercises all variants. Extending that check would require
additional facts about the catalog and the story's contents.

[Read the evidence and measurement limits](measurements.md) · [Run the example](README.md)
