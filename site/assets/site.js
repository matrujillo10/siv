"use strict";
(() => {
  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

  // Match the browser chrome to the shared stylesheet.
  const theme = $('meta[name="theme-color"]');
  if (theme) theme.content = getComputedStyle(document.body).backgroundColor;

  // Keep all ideas readable until both controls are available.
  const controls = $(".idea-controls");
  if (controls) {
    const slides = $$("#idea-list article");
    const [previous, next] = $$("button", controls);
    let current = 0;
    function show(index) {
      current = (index + slides.length) % slides.length;
      slides.forEach((slide, i) => { slide.hidden = i !== current; });
      $("span", controls).textContent = (current + 1) + " / " + slides.length;
    }
    previous.addEventListener("click", () => show(current - 1));
    next.addEventListener("click", () => show(current + 1));
    controls.addEventListener("keydown", (event) => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
      event.preventDefault();
      show(current + (event.key === "ArrowRight" ? 1 : -1));
    });
    // Select a linked idea before the browser scrolls to the fragment.
    const linkedSlide = () => slides.findIndex(slide => slide.id && location.hash === "#" + slide.id);
    show(Math.max(0, linkedSlide()));
    window.addEventListener("hashchange", () => {
      const index = linkedSlide();
      if (index >= 0) {
        show(index);
        slides[index].scrollIntoView();
      }
    });
    $(".ideas").setAttribute("aria-roledescription", "carousel");
    controls.hidden = false;
  }

  // Copy buttons, on shell commands only.
  $$('.code[data-lang="bash"]').forEach((block) => {
    const button = document.createElement("button");
    const name = `Copy ${$("pre", block).getAttribute("aria-label")}`;
    button.type = "button";
    button.className = "copy";
    button.textContent = "Copy";
    button.setAttribute("aria-label", name);
    button.addEventListener("click", async () => {
      const code = $("code", block);
      let done = "Copied";
      try {
        await navigator.clipboard.writeText(code.textContent);
      } catch {
        getSelection().selectAllChildren(code);
        done = "Selected";
      }
      button.textContent = done;
      button.setAttribute("aria-label", done === "Copied" ? "Copied" : "Commands selected. Copy them with your keyboard.");
      setTimeout(() => { button.textContent = "Copy"; button.setAttribute("aria-label", name); }, 2000);
    });
    block.append(button);
  });

  // The docs menu starts closed where it would push the article down.
  const menu = $(".menu");
  if (menu) {
    const narrow = matchMedia("(max-width: 899px)");
    const sync = () => { menu.open = !narrow.matches; };
    narrow.addEventListener("change", sync);
    sync();
    const side = menu.parentElement;
    const here = $('[aria-current="page"]', menu);
    if (here && !narrow.matches) side.scrollTop = here.offsetTop - side.clientHeight / 2;
  }

  // Search: titles, headings and optional exact terms. The index is a script so that it also loads from file://.
  const box = $("#q");
  if (box) {
    const root = document.body.dataset.root;
    box.disabled = false;
    const list = $("#q-results");
    const status = $("#q-status");
    let loading;
    const load = () => (loading ??= new Promise((ok, fail) => {
      const s = document.createElement("script");
      s.src = `${root}assets/search-index.js`;
      s.onload = () => ok(window.SIV_INDEX);
      s.onerror = () => { loading = undefined; fail(new Error("index")); };
      document.head.append(s);
    }));
    const row = (href, title, context) => {
      const li = document.createElement("li");
      const a = document.createElement("a");
      a.href = root + href;
      a.append(title);
      if (context) {
        const span = document.createElement("span");
        span.textContent = context;
        a.append(span);
      }
      li.append(a);
      return li;
    };
    const region = box.closest(".search");
    let revision = 0;
    function closeResults() {
      ++revision; // A pending index load must not reopen a dismissed list.
      list.hidden = true;
      status.textContent = "";
    }
    // Exact tutorial phrases. Never add these words to unrelated headings.
    const phrases = new Map([
      ["s3 before commit", "checkout"],
      ["checkout before commit", "checkout"],
      ["why timing matters", "checkout upload"],
    ]);
    const search = async ({ focusFirst = false } = {}) => {
      const normalized = box.value.trim().toLowerCase().replace(/\s+/g, " ");
      const query = phrases.get(normalized) ?? normalized;
      if (!query) { closeResults(); return; }
      // Keep "no" and "evidence" independent outside this exact verdict.
      const words = query === "no evidence" ? ["no_evidence"] : query.split(" ");
      const request = ++revision;
      let index;
      try { index = await load(); } catch { index = null; }
      if (request !== revision) return;
      const hits = (index ?? [])
        .map(([page, heading, url, terms = [], context = []]) => {
          const main = (heading || page).toLowerCase();
          const matches = (word) => main.includes(word) || terms.includes(word);
          // Context can qualify a heading match, but never create or rank one.
          if (!words.every((w) => matches(w) || page.toLowerCase().includes(w) || context.includes(w))) return null;
          if (heading && !words.some(matches)) return null;
          const score = (heading ? 0 : 3) + (main.startsWith(words[0]) ? 2 : 0) + words.filter(matches).length;
          return { page, heading, url, score };
        })
        .filter(Boolean)
        .sort((a, b) => b.score - a.score);
      const shown = hits.slice(0, 8);
      const empty = document.createElement("li");
      empty.className = "empty";
      empty.textContent = index ? "No matching page or section. Try one word, such as “binder” or “baseline”." : "The search index didn’t load. Use the menu instead.";
      list.replaceChildren(...(shown.length ? shown.map((h) => row(h.url, h.heading || h.page, h.heading && h.page)) : [empty]));
      list.hidden = false;
      status.textContent = shown.length ? `${hits.length} ${hits.length === 1 ? "result" : "results"}, showing ${shown.length}` : empty.textContent;
      // Only the request that rendered these results may move focus.
      if (focusFirst && document.activeElement === box) $("a", list)?.focus();
    };
    // Follow native Tab order. Moving between the input and links stays inside.
    function dismissOutside(e) {
      if (!region.contains(e.target)) closeResults();
    }
    document.addEventListener("focusin", dismissOutside);
    document.addEventListener("pointerdown", dismissOutside);
    document.addEventListener("keydown", (e) => {
      if (e.key !== "Escape") return;
      // An external Escape can arrive before focusin and before the list opens.
      closeResults();
      if (region.contains(e.target)) {
        box.value = "";
        box.focus();
      }
    });
    box.addEventListener("input", () => search());
    box.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowDown" || !box.value.trim()) return;
      e.preventDefault();
      if (list.hidden) return search({ focusFirst: true });
      $("a", list)?.focus();
    });
    list.addEventListener("keydown", (e) => {
      const links = $$("a", list);
      const at = links.indexOf(document.activeElement);
      if (e.key === "ArrowDown") { e.preventDefault(); links[at + 1]?.focus(); }
      if (e.key === "ArrowUp") { e.preventDefault(); (links[at - 1] ?? box).focus(); }
    });
  }
})();
