"""Close a two-hop Maven dependency path with one test-scoped reference."""
RULE = "build.no_cycles"


def finding(site):
    path, line, dependency = site
    return f"source/{path}#{dependency}", line


def snapshot(rev, files, subjects, edit, first, second):
    return {
        "rev": rev, "files": files, "subjects": subjects, "edited_subjects": subjects + 1,
        "edit": edit, "additional_hits": [finding(first), finding(second)],
    }


# Each case gives the new C -> A declaration, then the existing A -> B and B -> C.
FIXTURE = snapshot(
    None, 4, 2,
    ("api/pom.xml", 10, "example:cli"),
    ("cli/pom.xml", 10, "example:service"),
    ("service/pom.xml", 10, "example:api"),
)
PROJECTS = {
    "apache/camel": snapshot(
        "866f70758d2765632a945689a7ba7aaa197461b4", 764, 956,
        ("core/camel-api/pom.xml", 42, "org.apache.camel:camel-as2"),
        ("components/camel-as2/camel-as2-component/pom.xml", 50, "org.apache.camel:camel-as2-api"),
        ("components/camel-as2/camel-as2-api/pom.xml", 40, "org.apache.camel:camel-api"),
    ),
    "apache/druid": snapshot(
        "2d29b3804d35d9744cf6c0cf26bced43de5f33c7", 81, 374,
        ("multi-stage-query/pom.xml", 37, "org.apache.druid.extensions:druid-testing-tools"),
        ("extensions-core/testing-tools/pom.xml", 70, "org.apache.druid:druid-services"),
        ("services/pom.xml", 54, "org.apache.druid:druid-multi-stage-query"),
    ),
    "apache/dubbo": snapshot(
        "2e7f28f7adbaef8744c477dd5befb5e60ea2c1b9", 121, 425,
        ("dubbo-remoting/dubbo-remoting-api/pom.xml", 34, "org.apache.dubbo:dubbo-rpc-injvm"),
        ("dubbo-rpc/dubbo-rpc-injvm/pom.xml", 34, "org.apache.dubbo:dubbo-rpc-api"),
        ("dubbo-rpc/dubbo-rpc-api/pom.xml", 44, "org.apache.dubbo:dubbo-remoting-api"),
    ),
    "apache/flink": snapshot(
        "3e09a07c62b13fa1255c43467f140be74261f4ae", 174, 609,
        ("flink-metrics/flink-metrics-core/pom.xml", 37, "org.apache.flink:flink-core"),
        ("flink-core/pom.xml", 63, "org.apache.flink:flink-core-api"),
        ("flink-core-api/pom.xml", 43, "org.apache.flink:flink-metrics-core"),
    ),
    "apache/hive": snapshot(
        "ed3c9d0853c5fbb8b9176053c93460ae0b5657db", 82, 179,
        ("service/pom.xml", 35, "org.apache.hive:hive-streaming"),
        ("streaming/pom.xml", 127, "org.apache.hive:hive-cli"),
        ("cli/pom.xml", 51, "org.apache.hive:hive-service"),
    ),
    "apache/shardingsphere": snapshot(
        "32b85d3af1a3de7fbbe3d2020cde1d27e0199e36", 451, 1102,
        ("infra/exception/pom.xml", 30, "org.apache.shardingsphere:shardingsphere-infra-util"),
        ("infra/util/pom.xml", 30, "org.apache.shardingsphere:shardingsphere-infra-spi"),
        ("infra/spi/pom.xml", 30, "org.apache.shardingsphere:shardingsphere-infra-exception"),
    ),
    "apache/zeppelin": snapshot(
        "a3e798a557805c36d5cf337cd20e4e1d6f4a7e37", 59, 33,
        ("zeppelin-common/pom.xml", 41, "org.apache.zeppelin:zeppelin-jupyter-interpreter"),
        ("zeppelin-jupyter-interpreter/pom.xml", 95, "org.apache.zeppelin:zeppelin-interpreter"),
        ("zeppelin-interpreter/pom.xml", 46, "org.apache.zeppelin:zeppelin-common"),
    ),
    "netty/netty": snapshot(
        "7f141a0f681efd9428b69dfa6928ef657c802993", 65, 321,
        ("resolver/pom.xml", 36, "io.netty:netty-codec-base"),
        ("codec-base/pom.xml", 46, "io.netty:netty-transport"),
        ("transport/pom.xml", 52, "io.netty:netty-resolver"),
    ),
}


def include(case, path):
    return path.split("/")[-1] == "pom.xml"


def mutate(case, source):
    path, line, dependency = case["edit"]
    group, artifact = dependency.split(":")
    pom = source / path
    lines = pom.read_bytes().splitlines(keepends=True)
    if lines[line - 2].strip() != b"<dependencies>":
        raise AssertionError(f"Expected a dependency list at {path}:{line - 1}")
    lines.insert(line - 1, f"""    <dependency>
      <groupId>{group}</groupId>
      <artifactId>{artifact}</artifactId>
      <version>${{project.version}}</version>
      <scope>test</scope>
    </dependency>
""".encode())
    pom.write_bytes(b"".join(lines))
    return finding(case["edit"])
