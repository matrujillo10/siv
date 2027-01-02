"use strict";
(() => {
  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

  // Match the browser chrome to the shared stylesheet.
  const theme = $('meta[name="theme-color"]');
  if (theme) theme.content = getComputedStyle(document.body).backgroundColor;

  // The reports are complete in the HTML. Reveal the excerpt once it is on screen.
  if ("IntersectionObserver" in window && matchMedia("(prefers-reduced-motion: no-preference)").matches) {
    // A sliver of the frame can be visible below the fold before the command is.
    const threshold = .6;
    const visible = new IntersectionObserver(entries => {
      for (const { target, intersectionRatio } of entries) {
        if (intersectionRatio < threshold) continue;
        visible.unobserve(target);
        target.classList.add("playing");
      }
    }, { threshold });
    for (const terminal of $$(".terminal")) {
      // Reserve the final line breaks while the cursor moves through a wrapped command.
      const command = $(".term-command code", terminal);
      command.replaceChildren(...[...command.textContent].map((char, pos) => {
        const key = document.createElement("span");
        key.textContent = char;
        key.style.setProperty("--pos", pos);
        return key;
      }));
      const replay = $("button", terminal);
      replay.hidden = false;
      replay.addEventListener("click", () => {
        visible.unobserve(terminal);
        $("details", terminal).open = false;
        terminal.classList.remove("playing");
        void terminal.offsetWidth;
        terminal.classList.add("playing");
      });
      visible.observe(terminal);
    }
  }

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

  // Copy only commands and the explicit onboarding prompt.
  $$('.code[data-lang="bash"], .code[data-lang="prompt"]').forEach((block) => {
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
      button.setAttribute("aria-label", done === "Copied" ? "Copied" : "Text selected. Copy it with your keyboard.");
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


// Keep the original SVG as the resting shape. Pointer attraction only changes
// its geometry, never the positions of controls, labels or focus targets.
(() => {
  const strands = document.querySelector(".strands");
  if (!strands || !window.CSS?.supports("selector(:has(*))")) return;
  const motion = window.matchMedia("(prefers-reduced-motion: no-preference) and (forced-colors: none)");
  const panels = document.querySelectorAll(".intro, .query-path, .path-picker");
  const paths = [...strands.querySelectorAll("path")].map(path => {
    // Absolute M followed by cubic segments in a 1000 × 160 viewBox.
    const original = path.getAttribute("d");
    const coords = original.replace(/[MC]/g, "").trim().split(/\s+/).map(Number);
    return { path, original, coords };
  });
  const pulses = strands.querySelector("svg").cloneNode(true);
  pulses.classList.add("pulses");
  strands.append(pulses);
  const lights = pulses.querySelectorAll("path");
  let frame, last, x, y, tx, ty, power = 0, active = 0;
  const enabled = () => motion.matches && !document.hidden;
  function schedule() {
    if (!frame && enabled()) frame = requestAnimationFrame(draw);
  }
  function draw(now) {
    frame = 0;
    const ease = 1 - Math.exp(-Math.min(40, now - last || 16) / 95);
    last = now;
    x += (tx - x) * ease;
    y += (ty - y) * ease;
    power += (active - power) * ease;
    if (power < .002 && !active) power = 0;
    const box = strands.getBoundingClientRect();
    const u = (x - box.left) * 1000 / (box.width || 1);
    const v = (y - box.top) * 160 / (box.height || 1);
    paths.forEach(({ path, original, coords }, i) => {
      let d = original;
      if (power && box.width && box.height && v > -300 && v < 460) {
        const points = coords.slice();
        for (let j = 2; j < points.length - 2; j += 2) {
          const dx = u - points[j], dy = v - points[j + 1];
          const pull = power * Math.exp(-((dx / 180) ** 2 + (dy / 165) ** 2));
          points[j] += dx * pull * .28;
          points[j + 1] += dy * pull * .62;
        }
        d = "M " + points.slice(0, 2).join(" ") + " C " + points.slice(2).join(" ");
      }
      path.setAttribute("d", d);
      lights[i].setAttribute("d", d);
    });
    for (const panel of panels) {
      const rect = panel.getBoundingClientRect();
      if (!rect.width || !rect.height) continue;
      const localX = x - rect.left, localY = y - rect.top;
      const near = Math.max(0, 1 - Math.max(-localY, localY - rect.height, 0) / 190) * power;
      panel.style.setProperty("--spot-x", localX + "px");
      panel.style.setProperty("--spot-y", localY + "px");
      panel.style.setProperty("--light", String(.105 * near));
      panel.style.setProperty("--parallax-x", (localX / rect.width - .5) * near * 15 + "px");
      panel.style.setProperty("--parallax-y", Math.max(-10, Math.min(10, (localY / rect.height - .5) * 20)) * near + "px");
    }
    if (power && (Math.hypot(tx - x, ty - y) > .2 || Math.abs(power - active) > .002)) schedule();
    else last = 0;
  }
  function leave() { active = 0; if (power) schedule(); }
  function sync() {
    if (frame) cancelAnimationFrame(frame);
    frame = last = active = power = 0;
    paths.forEach(({ path, original }, i) => {
      path.setAttribute("d", original);
      lights[i].setAttribute("d", original);
    });
    for (const panel of panels) {
      for (const key of ["spot-x", "spot-y", "light", "parallax-x", "parallax-y"])
        panel.style.removeProperty("--" + key);
    }
  }
  window.addEventListener("pointermove", event => {
    if (event.pointerType === "touch" || !enabled()) return;
    tx = event.clientX;
    ty = event.clientY;
    if (!power) { x = tx; y = ty; }
    active = 1;
    schedule();
  }, { passive: true });
  document.documentElement.addEventListener("pointerleave", leave);
  window.addEventListener("blur", leave);
  window.addEventListener("resize", sync);
  window.addEventListener("scroll", () => { if (power) schedule(); }, { passive: true });
  motion.addEventListener("change", sync);
  document.addEventListener("visibilitychange", sync);
})();
