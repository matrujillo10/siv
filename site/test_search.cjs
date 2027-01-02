// Optional offline check of the built search handler, with a minimal DOM.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const read = name => fs.readFileSync(path.join(__dirname, "dist", "assets", name), "utf8");

const events = () => ({ addEventListener(name, handler) { this[name] = handler; } });

function createSearch(load = finish => finish()) {
  const links = () => list.items.flatMap(item => item.children);
  const region = { contains(target) { return target === box || target === list || links().includes(target); } };
  const box = { ...events(), closest(selector) { assert.equal(selector, ".search"); return region; }, focus };
  const list = {
    ...events(), hidden: true, items: [],
    replaceChildren(...items) { this.items = items; },
    querySelector() { return links()[0]; },
    querySelectorAll: links,
  };
  const status = {};
  const window = {};
  const document = {
    ...events(),
    body: { dataset: { root: "../" } },
    querySelector(selector) {
      return { "#q": box, "#q-results": list, "#q-status": status }[selector] || null;
    },
    querySelectorAll() { return []; },
    createElement() { return { focus, children: [], append(child) { this.children.push(child); } }; },
    head: {
      append(script) {
        assert.equal(script.src, "../assets/search-index.js");
        load(() => {
          vm.runInNewContext(read("search-index.js"), { window });
          script.onload();
        });
      },
    },
  };
  vm.runInNewContext(read("site.js"), { window, document });

  async function search(query) {
    box.value = query;
    await box.input();
    return links().map(link => link.href);
  }

  function focus() {
    document.activeElement = this;
    document.focusin?.({ target: this });
  }

  async function key(key) {
    const target = document.activeElement;
    const event = { key, target, preventDefault() {} };
    const pending = target === box ? box.keydown(event) : links().includes(target) && list.keydown(event);
    document.keydown?.(event);
    await pending;
  }
  return { box, document, window, list, status, links, search, key, focus };
}

async function checkLoading(action) {
  // Hold the real index script until the intervening input or focus event.
  let release;
  const { box, document, list, status, links, search, key, focus } = createSearch(finish => {
    assert.equal(release, undefined, "share one pending index load");
    release = finish;
  });
  const outside = { focus };
  box.focus();
  const pending = [search("r"), key("ArrowDown")];
  if (action === "type") pending.push(search("rule"));
  if (action === "retype") pending.push(search("ru"), search("r"));
  if (action === "leave") outside.focus();
  assert.equal(list.hidden, true);
  release();
  await Promise.all(pending);
  if (action === "leave") {
    assert.equal(list.hidden, true, action);
    assert.equal(status.textContent, "");
    assert.equal(document.activeElement, outside);
    assert.equal(box.value, "r");
  } else {
    assert.equal(list.hidden, false);
    assert.ok(links().length);
    if (action === "navigate") {
      assert.equal(document.activeElement, links()[0], "honour the current ArrowDown");
    } else {
      assert.equal(document.activeElement, box, "stale ArrowDown must not steal focus: " + action);
      if (action === "type") {
        assert.equal(box.value, "rule");
        assert.deepEqual(links().map(link => link.href), await createSearch().search("rule"));
      }
    }
  }
}

async function checkPendingEscape(external, arrow, next) {
  let release;
  const { box, document, list, status, links, search, key, focus } = createSearch(finish => { release = finish; });
  const outside = { focus };
  box.focus();
  const pending = [search("r")];
  if (arrow) pending.push(key("ArrowDown"));
  // Simulate an external Escape target without delivering focusin first.
  if (external) document.activeElement = outside;
  await key("Escape");
  assert.equal(list.hidden, true);
  assert.equal(document.activeElement, external ? outside : box);
  if (next) {
    if (external) box.focus();
    pending.push(search("checkout"));
  }
  release();
  await Promise.all(pending);
  if (next) {
    assert.equal(box.value, "checkout");
    assert.equal(document.activeElement, box, "earlier navigation must not focus a later query");
    assert.equal(list.hidden, false);
    assert.deepEqual(links().map(link => link.href), ["../docs/tutorial.html"]);
    assert.equal(status.textContent, "1 result, showing 1");
  } else {
    assert.equal(list.hidden, true, "Escape must cancel a pending load even without focusin");
    assert.equal(status.textContent, "");
    assert.equal(box.value, external ? "r" : "");
    assert.equal(document.activeElement, external ? outside : box);
  }
}

const { box, document, window, list, status, links, search, key, focus } = createSearch();

async function checkFocus() {
  const outside = { focus };
  box.focus();
  const pending = search("rule");
  outside.focus();
  await pending;
  assert.equal(list.hidden, true, "a late index must not reopen the list");

  box.focus();
  await search("rule");
  await key("ArrowDown");
  assert.equal(document.activeElement, links()[0]);
  await key("ArrowUp");
  assert.equal(document.activeElement, box);
  // Model focusin after native Tab moves through and beyond the results.
  for (const link of links()) {
    link.focus();
    assert.equal(list.hidden, false);
  }
  outside.focus();
  assert.equal(list.hidden, true);
  assert.equal(status.textContent, "");
  assert.equal(box.value, "rule");
  await key("Escape");
  assert.equal(document.activeElement, outside);

  box.focus();
  await key("ArrowDown");
  assert.equal(list.hidden, false);
  assert.equal(document.activeElement, links()[0]);
  await key("ArrowDown");
  assert.equal(document.activeElement, links()[1]);
  await key("Escape");
  assert.equal(box.value, "");
  assert.equal(list.hidden, true);
  assert.equal(document.activeElement, box);

  await search("checkout");
  document.pointerdown({ target: links()[0] });
  assert.equal(list.hidden, false);
  document.pointerdown({ target: outside });
  assert.equal(list.hidden, true);
  await search("checkout");
  await key("Escape");
  assert.equal(box.value, "");
  assert.equal(list.hidden, true);
  await search("checkout");
  document.activeElement = outside; // Escape fallback without a focusin event.
  await key("Escape");
  assert.equal(list.hidden, true);
  assert.equal(document.activeElement, outside);
  box.focus();
}

async function check() {
  for (const action of ["type", "retype", "leave", "navigate"]) await checkLoading(action);
  for (const external of [false, true]) {
    for (const arrow of [false, true]) {
      for (const next of [false, true]) await checkPendingEscape(external, arrow, next);
    }
  }
  await checkFocus();
  const glossary = "../docs/glossary.html";
  for (const query of ["monorepo", "pre-commit", "production", "gallery", "migration", "pilot"]) {
    assert.ok((await search(query)).includes("../examples/index.html#production"), query);
  }
  for (const query of ["backend", "queries in loops", "n+1", "worker deadlines", "foreign keys", "migration heads", "binder setup"]) {
    assert.ok((await search(query)).includes("../examples/index.html#backend-setup"), query);
  }
  assert.ok((await search("tanstack")).includes("../examples/index.html#survey"));
  for (const [terms, fragment] of [
    ["posthog serializer", "posthog"], ["etcd cronjob", "etcd"],
    ["commits timings", "upstream"], ["pytorch existing", "already-present"],
    ["maven cycles", "dubbo"], ["cpython duplicate test", "cpython"], ["tanstack private", "tanstack"]]) {
    assert.ok((await search(terms)).includes("../examples/index.html#" + fragment), terms);
  }
  for (const query of ["NO_EVIDENCE", "no evidence", "  No   EVIDENCE "]) {
    assert.deepEqual(await search(query), [glossary, "../docs/cli-reference.html#verdicts-and-coverage"], query);
  }
  assert.deepEqual(await search("put_object"), ["../docs/overview.html#fixture", "../docs/overview.html#shop"]);
  assert.ok((await search("quantifier witnesses")).includes("../docs/cli-reference.html#explaining-quantifier-witnesses"));
  assert.deepEqual(await search("FAIL"), [
    glossary,
    "../docs/extract-python-reference.html#failure-behaviour",
    "../docs/extract-sql-reference.html#fails-closed-exit-1-error-fileline-message-on-stderr-nothing-on-stdout",
    "../docs/extract-k8s-reference.html#fail-closed",
    "../docs/extract-scip-reference.html#fail-closed",
    "../docs/cli-reference.html#extraction-failures",
    "../docs/cli-reference.html#verdicts-and-coverage",
  ]);
  for (const query of ["no", "evidence", "fail closed"]) {
    assert.ok(!(await search(query)).includes(glossary), query);
  }
  const page = "../docs/tutorial.html";
  const inventory = page + "#move-an-external-http-read-out-of-a-database-transaction";
  for (const query of ["checkout", "checkout s3", "checkout before commit", "  Checkout   BEFORE commit  ", "S3 before commit", "  s3   BEFORE Commit "]) {
    assert.deepEqual(await search(query), [page], query);
  }
  // Pin the checkout URLs independently of the generator's section list.
  const checkoutURLs = [
    "1-build-the-cli", "2-find-the-bug", "3-defer-the-upload", "4-check-the-evidence",
    "experiment-with-an-empty-check", "5-check-the-rule-with-z3", "try-the-three-case-shop",
    "explore-the-golden-set", "where-to-go-next",
  ].map(anchor => `docs/tutorial.html#${anchor}`);
  const rows = Array.from(window.SIV_INDEX);
  const actual = rows.filter(([, , , , context = []]) => context.includes("checkout"))
    .map(row => row[2]);
  assert.deepEqual(actual.sort(), checkoutURLs.sort(), "Checkout tutorial URLs");
  for (const [query, anchor] of [
    ["checkout upload", "3-defer-the-upload"],
    ["why timing matters", "3-defer-the-upload"],
    [" WHY   timing Matters ", "3-defer-the-upload"],
    ["checkout bug", "2-find-the-bug"],
    ["checkout evidence", "4-check-the-evidence"],
    ["checkout defer", "3-defer-the-upload"],
    ["DEFER  checkout", "3-defer-the-upload"],
    ["checkout shop", "try-the-three-case-shop"],
    ["SMTP", "try-the-three-case-shop"],
    ["checkout smtp", "try-the-three-case-shop"],
  ]) {
    assert.deepEqual(await search(query), [`${page}#${anchor}`], query);
  }
  for (const query of ["inventory", "inventory sync", "INVENTORY  http"]) {
    assert.deepEqual(await search(query), [inventory], query);
  }
  for (const query of ["s3 before commit inventory", "checkout before commit inventory", "why timing matters http", "checkout inventory", "checkout http", "checkout fetch", "checkout sync", "inventory smtp", "smtp timeout"]) {
    assert.deepEqual(await search(query), [], query);
  }
  assert.deepEqual(await search("ADR"), []);
  assert.ok((await search("controller db")).includes("../docs/rules-code.html#controller"));
  assert.ok((await search("requests")).includes("../docs/rules-code.html#service-imports"));
  assert.ok((await search("arch.layer_isolation")).includes("../docs/rules-code.html#example"));
  const queries = await search("arch.queries_in_db");
  for (const target of ["language.html#1-core-examples", "apply-a-rule.html#tests", "rules-code.html#queries"]) {
    assert.ok(queries.includes("../docs/" + target), target);
  }
  assert.ok((await search("extract map evaluate")).includes("../docs/overview.html#evaluation"));
  assert.ok((await search("arch.module_imports")).includes("../docs/rules-code.html#imports"));
  for (const [query, section] of [
    ["facts stats", "cli.html#inspect"], ["python exit", "cli.html#3-semantic-exit-codes"],
    ["baseline freeze", "baselines.html#freeze"], ["controller baseline", "baselines.html#new-query"],
    ["stale prune", "baselines.html#prune"],
    ["celery imports", "rules-code.html#worker-startup"],
    ["django queryset", "rules-code.html#list-queries"],
    ["bitnami disruption", "rules-infra.html#budget"],
    ["django partial", "tutorial.html#when-a-callback-argument-runs-before-commit"],
    ["canary readiness", "rules-infra.html#selector"],
    ["complexity regression", "baselines.html#complexity"],
    ["httprouter", "language.html#go-signature"],
    ["changes.guide", "language.html#guide-change"],
    ["governance", "cli.html#verifier-governance"],
    ["govern authorize", "cli.html#governance-review"],
  ]) assert.ok((await search(query)).includes("../docs/" + section), query);
  for (const [term, section] of [
    ["py.query", "extract"], ["binder", "map"], ["verdict", "evaluate"],
    ["stale entry", "report"], ["blind spot", "limits"],
  ]) assert.ok((await search("glossary " + term)).includes(glossary + "#" + section), term);
  assert.ok((await search("fingerprint")).includes("../docs/glossary-reference.html#4-observation--evaluation"));
  for (const [term, level] of [["intrinsic", "l0"], ["binder", "l1"], ["fixture", "l2"]]) {
    assert.ok((await search("python " + term)).includes("../docs/architecture.html#" + level), term);
  }
  assert.ok((await search("using source builds")).includes("../docs/roadmap.html#using-source-builds"));
  const solver = await search("smt");
  assert.ok(solver.length && !solver.includes(page));
  assert.ok((await search("simulation")).includes("../docs/overview.html#simulation"));
  assert.ok((await search("three-case shop")).includes(page + "#try-the-three-case-shop"));
  assert.deepEqual(await search("checkout inventory"), []);
  assert.equal(status.textContent, "No matching page or section. Try one word, such as “binder” or “baseline”.");
  assert.deepEqual(await search("checkout"), [page]);
  assert.equal(status.textContent, "1 result, showing 1");
  const plural = await search("rule");
  assert.ok(plural.length > 1);
  assert.match(status.textContent, /^(?:[2-9]|[1-9]\d+) results, showing /);
  assert.ok(status.textContent.endsWith(`showing ${plural.length}`));
  console.log("Search checks passed");
}

check().catch(error => { console.error(error); process.exitCode = 1; });
