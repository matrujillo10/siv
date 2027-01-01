# `arch.ports_have_implementations`

Every interface declared in the ports layer has at least one implementation: no port is left without an adapter.

## Parameters

| parameter | default | meaning |
|---|---|---|
| `ports` | *(required)* | the namespace that holds the ports (`orderdesk.domain.ports`, `src/ports`, ...) |

```siv
use arch.ports_have_implementations(ports: "orderdesk.domain.ports")
```

## What it decides

One finding per `Type` of `kind == "interface"` defined in a module under `ports` that no type implements
(`Type.implements`). The finding points at the interface's definition.

## Limits: what the indexer calls an implementation

`Type.implements` is the indexer's `is_implementation` relationship, so the rule sees exactly what each indexer
reports:

* **scip-python:** an explicit subclass of the protocol (`class Sql(OrderRepository)`). A class that only
  satisfies a `Protocol` structurally, without naming it as a base class, is **not** an implementation for the
  indexer: the rule reports the port. Python ports meant to be satisfied structurally should be excepted, or
  declared with explicit bases.
* **scip-typescript:** `class X implements I`, as in the committed fixtures. Structural conformance without
  `implements` has not been checked against the indexer and should be assumed not to be recorded.
* **scip-go:** implicit interface satisfaction is recorded by scip-go, so Go ports are decided exactly.

An interface in `ports` implemented only by a package outside the scope (another index) is not seen either.
A `ports` that matches no interface evaluates zero entities: `PASS (0 entities evaluated)`, `NO_EVIDENCE` with
`--strict-coverage`. Abstract base classes (`kind == "class"`) are not interfaces and are not checked.
