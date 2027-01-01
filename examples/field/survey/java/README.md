# Catch a test dependency that closes a build cycle

A developer working on Druid’s multi-stage query engine might reach for
`druid-testing-tools` in a test. But [those tools already depend on
`druid-services`](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/extensions-core/testing-tools/pom.xml#L70-L75),
which [depends on the query engine](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/services/pom.xml#L54-L58).
Adding the tools to the engine’s
[dependency list](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/multi-stage-query/pom.xml#L36)
would leave no module in that loop able to build first.

Maven calls the projects built together the *reactor*. Its [project sorter](https://github.com/apache/maven/blob/63b9492b1e8553783df1d75e54fe3a86c8807433/impl/maven-core/src/main/java/org/apache/maven/project/ProjectSorter.java#L98-L114)
uses dependency coordinates to order projects, including dependencies with
`test` and `provided` scope. Its [graph builder reports cycles as errors](https://github.com/apache/maven/blob/63b9492b1e8553783df1d75e54fe3a86c8807433/impl/maven-core/src/main/java/org/apache/maven/graph/DefaultGraphBuilder.java#L109-L114).

The [SIV rule](policy/rules/no_cycles.siv) reports each declaration on a
cycle. The [extractor](extractor/extract.py) links one declaration to the
next when the first refers to the project containing the second. That
keeps the source line for every step. A module that merely depends on a
cycle stays clear, as the [integration test](siv/integration/mutual.toml) shows.

```siv
invariant {
  for d: Dependency
  forbid d.reaches(d, via: precedes)
}
```

## Run it

Use Python 3.12, Z3 and the [source CLI](../../README.md#select-the-source-cli)
on PATH. Run from the SIV repository root. The first command uses a local
fixture. The others stream pinned GitHub source archives and select only
`pom.xml` files. No JDK or Maven installation is needed.

```bash
python3 examples/field/survey/run.py java
python3 examples/field/survey/run.py java --repo apache/druid
python3 examples/field/survey/run.py java --all --json
```

The driver adds a single test dependency to a temporary copy, checks all
three declaration IDs and opening lines, then restores the original files.
For Druid, the new finding is at `multi-stage-query/pom.xml:37`. The
other two point to `extensions-core/testing-tools/pom.xml:70` and
`services/pom.xml:54`. See the [repair guide](policy/docs/no_cycles.md).

## Results on eight pinned trees

Each path shows **A → B → C**. The replay adds the dependency **C → A**.
The links in the last column point to the two existing
declarations and the dependency list edited in the copy. Project counts
include the root. Local counts are the subjects checked by SIV. An
independent XML scan counted the subset explicitly marked
`<scope>test</scope>` in the original POMs.

| Repository | POMs | Projects | Direct dependencies | Local | Test | Existing path |
|---|---:|---:|---:|---:|---:|---|
| [Camel](https://github.com/apache/camel/blob/866f70758d2765632a945689a7ba7aaa197461b4/pom.xml#L71) | 764 | 739 | 6,193 | 956 | 222 | [as2](https://github.com/apache/camel/blob/866f70758d2765632a945689a7ba7aaa197461b4/components/camel-as2/camel-as2-component/pom.xml#L50) → [as2-api](https://github.com/apache/camel/blob/866f70758d2765632a945689a7ba7aaa197461b4/components/camel-as2/camel-as2-api/pom.xml#L40) → [api](https://github.com/apache/camel/blob/866f70758d2765632a945689a7ba7aaa197461b4/core/camel-api/pom.xml#L41) |
| [Druid](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/pom.xml#L199) | 81 | 81 | 2,067 | 374 | 172 | [testing-tools](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/extensions-core/testing-tools/pom.xml#L70) → [services](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/services/pom.xml#L54) → [multi-stage-query](https://github.com/apache/druid/blob/2d29b3804d35d9744cf6c0cf26bced43de5f33c7/multi-stage-query/pom.xml#L36) |
| [Dubbo](https://github.com/apache/dubbo/blob/2e7f28f7adbaef8744c477dd5befb5e60ea2c1b9/pom.xml#L76) | 121 | 108 | 796 | 425 | 76 | [rpc-injvm](https://github.com/apache/dubbo/blob/2e7f28f7adbaef8744c477dd5befb5e60ea2c1b9/dubbo-rpc/dubbo-rpc-injvm/pom.xml#L34) → [rpc-api](https://github.com/apache/dubbo/blob/2e7f28f7adbaef8744c477dd5befb5e60ea2c1b9/dubbo-rpc/dubbo-rpc-api/pom.xml#L44) → [remoting-api](https://github.com/apache/dubbo/blob/2e7f28f7adbaef8744c477dd5befb5e60ea2c1b9/dubbo-remoting/dubbo-remoting-api/pom.xml#L33) |
| [Flink](https://github.com/apache/flink/blob/3e09a07c62b13fa1255c43467f140be74261f4ae/pom.xml#L71) | 174 | 162 | 1,208 | 609 | 264 | [core](https://github.com/apache/flink/blob/3e09a07c62b13fa1255c43467f140be74261f4ae/flink-core/pom.xml#L63) → [core-api](https://github.com/apache/flink/blob/3e09a07c62b13fa1255c43467f140be74261f4ae/flink-core-api/pom.xml#L43) → [metrics-core](https://github.com/apache/flink/blob/3e09a07c62b13fa1255c43467f140be74261f4ae/flink-metrics/flink-metrics-core/pom.xml#L36) |
| [Hive](https://github.com/apache/hive/blob/ed3c9d0853c5fbb8b9176053c93460ae0b5657db/pom.xml#L33) | 82 | 58 | 1,001 | 179 | 31 | [streaming](https://github.com/apache/hive/blob/ed3c9d0853c5fbb8b9176053c93460ae0b5657db/streaming/pom.xml#L127) → [cli](https://github.com/apache/hive/blob/ed3c9d0853c5fbb8b9176053c93460ae0b5657db/cli/pom.xml#L51) → [service](https://github.com/apache/hive/blob/ed3c9d0853c5fbb8b9176053c93460ae0b5657db/service/pom.xml#L34) |
| [ShardingSphere](https://github.com/apache/shardingsphere/blob/32b85d3af1a3de7fbbe3d2020cde1d27e0199e36/pom.xml#L33) | 451 | 448 | 1,382 | 1,102 | 313 | [infra-util](https://github.com/apache/shardingsphere/blob/32b85d3af1a3de7fbbe3d2020cde1d27e0199e36/infra/util/pom.xml#L30) → [infra-spi](https://github.com/apache/shardingsphere/blob/32b85d3af1a3de7fbbe3d2020cde1d27e0199e36/infra/spi/pom.xml#L30) → [infra-exception](https://github.com/apache/shardingsphere/blob/32b85d3af1a3de7fbbe3d2020cde1d27e0199e36/infra/exception/pom.xml#L29) |
| [Zeppelin](https://github.com/apache/zeppelin/blob/a3e798a557805c36d5cf337cd20e4e1d6f4a7e37/pom.xml#L54) | 59 | 56 | 368 | 33 | 5 | [jupyter-interpreter](https://github.com/apache/zeppelin/blob/a3e798a557805c36d5cf337cd20e4e1d6f4a7e37/zeppelin-jupyter-interpreter/pom.xml#L95) → [interpreter](https://github.com/apache/zeppelin/blob/a3e798a557805c36d5cf337cd20e4e1d6f4a7e37/zeppelin-interpreter/pom.xml#L46) → [common](https://github.com/apache/zeppelin/blob/a3e798a557805c36d5cf337cd20e4e1d6f4a7e37/zeppelin-common/pom.xml#L40) |
| [Netty](https://github.com/netty/netty/blob/7f141a0f681efd9428b69dfa6928ef657c802993/pom.xml#L852) | 65 | 65 | 723 | 321 | 73 | [codec-base](https://github.com/netty/netty/blob/7f141a0f681efd9428b69dfa6928ef657c802993/codec-base/pom.xml#L46) → [transport](https://github.com/netty/netty/blob/7f141a0f681efd9428b69dfa6928ef657c802993/transport/pom.xml#L52) → [resolver](https://github.com/netty/netty/blob/7f141a0f681efd9428b69dfa6928ef657c802993/resolver/pom.xml#L35) |
| **Total** | **1,797** | **1,717** | **13,738** | **3,999** | **1,156** | |

All eight original graphs passed. Each edit added one subject and produced
three findings. A fresh run reproduced each edited verdict. Restoring the
original POMs cleared the findings. The
[case definitions](case.py) pin the commits, counts and expected locations.

## When to use this scope

The extractor follows literal `modules/module` directories recursively
from one root POM (model version 4.0.0). It reads each project’s own
`dependencies/dependency` elements. The [binder](siv/binder.siv) selects
references to a different project with matching group, artifact and version.
A project’s group and version may come from its parent declaration.
The extractor understands `${project.groupId}`, `${project.version}` and
`${project.parent.version}`. Two identical `${revision}` tokens can match
when the root declares a literal default and no member declares a conflicting
one. The token still differs from its literal default. In a two-project
control, writing `1.0` on one end and `${revision}` on the other hid a
cycle. A child-only revision setting can stop extraction. Version ranges
and other expressions stay unresolved. The [version and group test](siv/integration/different_version.toml)
shows why a matching artifact name alone cannot establish a return path.

The ID starts with the POM path and the dependency’s group and artifact.
Repeated pairs in one file get an ordinal suffix such as `#2`. The opening
`<dependency>` tag supplies the line number. Changing any input POM
invalidates the graph for the entire target.

Of the 13,738 declarations, 7,107 had no matching group and artifact in
the selected projects. Another 2,489 omitted the version, 118 involved
[dynamic names](https://github.com/apache/flink/blob/3e09a07c62b13fa1255c43467f140be74261f4ae/flink-table/flink-table-api-scala/pom.xml#L29)
and 25 used other version properties. These declarations stayed outside
the checked graph. The extractor also omits inherited lists, profiles,
plugins, extensions and imported dependency management. A passing graph
can therefore miss a cycle in Maven’s effective build.

**Check coverage before adopting this rule.** In a separate run on
Maven’s own 45 projects, all 248 declarations matching a local group and
artifact omitted the version. For example, [Maven Core references
`maven-utils`](https://github.com/apache/maven/blob/63b9492b1e8553783df1d75e54fe3a86c8807433/impl/maven-core/pom.xml#L55-L59)
and the [root manages its version](https://github.com/apache/maven/blob/63b9492b1e8553783df1d75e54fe3a86c8807433/pom.xml#L320-L324).
SIV reported **PASS with zero subjects** there. The [small managed example](siv/integration/no_matches.toml)
reproduces that coverage gap. For a build like that, supply resolved
dependencies from the effective Maven model and compare
the subject list with a trusted build before enabling the rule.

The [Cargo comparison](../rust-cycles/README.md) reuses this exact ruleset.
The two extractors select different declarations for the same cycle check.
