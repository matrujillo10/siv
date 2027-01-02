"use strict";
const fs=require("node:fs"), path=require("node:path"), vm=require("node:vm"), assert=require("node:assert/strict");
// Model controls using the built HTML and script. No native focus or rendering.
const root = process.argv[2] || path.join(__dirname, "dist");
const read=f=>fs.readFileSync(path.join(root,f),"utf8"), text=read("index.html");
assert(!/\bid="q"/.test(text));
assert.match(text, /<h1 id="headline">Build better systems\. <em>Faster\.<\/em><\/h1>/);
const intro = text.match(/<section class="intro"[^>]*>([\s\S]*?)<\/section>/)[1];
assert(intro.includes("Stop repeating the same comments in every code review."));
assert(intro.includes("Write them as rules your team, AI agents and CI can enforce."));
assert(!intro.includes("AI slop"));
const agentStart = text.split('id="agent-start"')[1].split("</section>")[0];
assert(agentStart.includes("AI slop") && agentStart.includes("discover-rules"));
assert.doesNotMatch(text, /Review less code|What would you|agent did poorly/);
assert(text.indexOf('id="query-title"') > 0 && text.indexOf('id="query-title"') < text.indexOf('id="h-hero"'));
for (const [id, message, verdict] of [["original","finding","FAIL"],["fixed","resolved","PASS"]]) {
  const selected = id==="original" ? " checked" : "";
  assert(text.includes('name="revision" id="'+id+'" aria-describedby="'+message+'"'+selected+'>'));
  assert(text.includes('<label for="'+id+'">'));
  assert(text.includes('<p id="'+message+'"><b>'+verdict+'</b>'));
}
assert(text.includes('href="docs/tutorial.html#when-a-callback-argument-runs-before-commit"'));
assert(text.includes('href="examples/index.html#shipping"'));
assert(text.includes('href="examples/index.html#hidden-cycle"'));
for (const target of ["language.html#go-signature", "baselines.html#complexity", "language.html#guide-change", "rules-infra.html#selector"]) {
  assert(text.includes('href="docs/' + target + '"'), target);
}
assert.match(text, /<h3>S3 before commit<\/h3>/);
assert.match(text, /<h3>Potential connection exhaustion<\/h3>/);
assert.doesNotMatch(text, /simulated flow|hundreds of agent-written PRs/i);
for (const page of [text, read("docs/index.html"), read("examples/index.html")]) {
  const header = page.match(/<header class="top">([\s\S]*?)<\/header>/)[1];
  assert.match(header, /<a class="mark"[^>]*>\s*<span class="strands" aria-hidden="true">/);
  assert(!page.slice(page.indexOf("</header>")).includes('class="strands"'));
  const repo = 'href="https://github.com/matrujillo10/siv"';
  assert.equal(header.split(repo).length - 1, 1);
  assert(header.includes('<a class="github" ' + repo + ' aria-label="GitHub">'));
  assert.match(header, /<svg aria-hidden="true" focusable="false"[^>]*>\s*<path d="M[^"]+"\/>\s*<\/svg>\s*<span class="hide-s">GitHub<\/span>/);
}
assert.doesNotMatch(text, /pause-motion|motion-toggle|Γ ⊨ φ/);
const css=read("assets/site.css");
// Chromium can lose the command and disclosure during incremental layout.
// Moving the size query to the parent also reproduces it. See test_terminal.html.
assert.doesNotMatch(css, /\.(?:terminal|study-graph|boundary)\s*\{[^}]*\bcontainer(?:-type)?\s*:[^;}]*\b(?:inline-)?size\b/i,
  "Check the terminal controls under partial HTML loads before adding size containment");
assert(css.includes("(prefers-reduced-motion: no-preference)"));
assert(css.includes("animation: signal 5s linear infinite;"));
const js=read("assets/site.js");
assert(js.includes("search-index") && !js.includes("fetch("));
assert(text.includes('<div class="idea-controls" hidden>'));
assert(!text.includes('aria-roledescription='));
assert.equal((text.match(/type="radio"/g)||[]).length,27);
assert(text.includes('href="#quickstart"') && text.includes('href="#agent-start"'));
assert(text.indexOf('id="field-studies"') < text.indexOf('id="quickstart"'));
const cases = [...text.matchAll(/<input [^>]*name="study" id="study-(\w+)" aria-controls="(\w+)-case"( checked)?>\s*<label for="study-(\w+)">[\s\S]*?<\/label>\s*<article id="(\w+)-case" class="study"[^>]*>([\s\S]*?)<\/article>/g)];
assert.deepEqual(cases.map(m => m[1]), ["posthog", "etcd", "worker", "dubbo", "production", "siv"]);
assert.deepEqual(cases.filter(m => m[3]).map(m => m[1]), ["posthog"]);
for (const [,id,controls,,label,article,body] of cases) {
  assert.deepEqual([controls, label, article], [id, id, id]);
  if (id === "production") {
    assert(body.includes('href="#production"') && body.includes("175.72 s") && body.includes("9.81 s"));
    continue;
  }
  assert(body.includes('data-lang="siv"'));
  assert.equal((body.match(/class="run-data"/g)||[]).length, 1);
  assert.equal((body.match(/class="terminal (?:before|after)"/g)||[]).length, 2);
  assert(body.includes('data-exit="1"') && body.includes('data-exit="0"'));
  assert(body.includes('aria-live="polite"') && body.includes("<b>FAIL</b>") && body.includes("<b>PASS</b>"));
  const versions = [...body.matchAll(/type="radio" name="(\w+)-version" id="([^"]+)" class="([^"]+)"( checked)?>\s*<label for="([^"]+)">/g)];
  assert.deepEqual(versions.map(m => m.slice(1)), [
    [id, id+"-before", "sr", " checked", id+"-before"],
    [id, id+"-after", "sr change", undefined, id+"-after"],
  ]);
}
assert(css.includes("input:checked + label + .study { display: grid; }"));
assert(css.includes(".study-graph:has(.change:checked) .cycle-return { display: none; }"));
assert(text.match(/<section class="boundary"[\s\S]*?<\/section>/)[0].includes('data-lang="siv"'));
assert(text.match(/<div class="trace-policy"[\s\S]*?<\/section>/)[0].includes('data-lang="siv"'));
assert(text.includes('href="#production"'));
const backend = [...text.matchAll(/<input [^>]*name="backend" id="([^"]+)" aria-controls="([^"]+)"( checked)?>\s*<label for="([^"]+)">[^<]+<\/label>\s*<article id="([^"]+)" class="case-detail"[^>]*>([\s\S]*?)<\/article>/g)];
assert.deepEqual(backend.map(m => m[2]), ["case-reads", "case-deadlines", "case-keys", "case-migrations"]);
assert.deepEqual(backend.filter(m => m[3]).map(m => m[2]), ["case-reads"]);
for (const [,id,panel,,label,article,body] of backend) {
  assert.equal(id, label);
  assert.equal(panel, article);
  assert(body.includes('<b>FAIL</b>') && body.includes('<b>PASS</b>'));
  assert.equal((body.match(/data-lang="siv"/g) || []).length, 2);
  assert(body.includes("<details>") && body.includes("Production snapshot"));
}
assert(css.includes("input:checked + label + .case-detail { display: grid; }"));
const steps=[...text.matchAll(/<input [^>]+type="radio" name="step" id="([^"]+)" aria-describedby="([^"]+)"( checked)?>\s*<label for="([^"]+)">[\s\S]*?<\/label>\s*<div id="([^"]+)" class="source-line">/g)];
assert.deepEqual(steps.map(s => s[1]), ["begin", "finalize", "audit", "upload", "put-object"]);
assert.equal(steps[0][3], " checked");
assert.equal(steps.filter(s=>s[3]).length,1);
for(const [,id,line,,label,desc] of steps){assert.equal(id,label);assert.equal(line,desc)}
assert(read("assets/site.css").includes("input:checked + label + .source-line { display: block; }"));
assert.match(text,/<details class="solution">\s*<summary>/);
const el=()=>({events:{},addEventListener(n,f){this.events[n]=f},setAttribute(n,v){this[n]=v}});
async function run(hash){
 const carousel=text.match(/<div id="idea-list"[\s\S]*?<\/section>/)[0];
 const slides=[...carousel.matchAll(/<article(?: id="([^"]+)")?>/g)].map(m=>({...el(),id:m[1],scrollIntoView(){this.scrolled=true}}));
 assert.equal((carousel.match(/data-lang="siv"/g)||[]).length,4);
 const blocks = [...text.matchAll(/<div class="code" data-lang="(?:bash|prompt)"><pre [^>]*aria-label="([^"]+)"><code>([\s\S]*?)<\/code>/g)].map(([,label,html]) => ({
   label, append(b){this.button=b},
   code:{textContent:html.replace(/<\/?span[^>]*>/g,"").replaceAll("&amp;","&").replaceAll("&quot;",'"')},
   querySelector(n){return n==="pre"?{getAttribute:()=>label}:this.code},
 }));
 assert.equal(slides.length,4);
 assert.equal(blocks.length,8);
 const commands=blocks.map(b=>b.code.textContent);
 assert.equal(commands[0], [
   "git clone https://github.com/matrujillo10/siv.git &&",
   "cd siv &&",
   "cargo build --locked -p siv-cli --target-dir target &&",
   'export PATH="$PWD/target/debug:$PATH"',
 ].join("\n"));
 assert.equal(commands[1],"siv --project examples/no-io-in-tx/shipping run");
 assert.equal(commands[2],"python3 examples/no-io-in-tx/shipping/check.py");
 assert.match(commands[3],/skills\/discover-rules\/SKILL\.md.*Wait for my review before editing files\./);
 assert.match(commands[4],/brew install matrujillo10\/tools\/siv/);
 assert.match(commands[5],/sha256sum -c sivlang_0\.1\.1-1_amd64\.deb\.sha256 &&\s+sudo apt install \.\/sivlang_0\.1\.1-1_amd64\.deb/);
 assert.match(commands[6],/siv test examples\/no-io-in-tx/);
 assert.match(commands[7],/siv --project examples\/no-io-in-tx\/example-project/);
 assert(text.includes('href="https://github.com/matrujillo10/siv/releases/tag/v0.1.1"'));
 const buttons=[el(),el()], span=el(), controls={...el(),hidden:true,querySelectorAll:()=>buttons,querySelector:()=>span};
 const ideas=el(), theme=el(), win=el(), location={hash}, timers=[];
 let copied,selected,fail=false;
 const document={body:{dataset:{root:"./"}},querySelector(s){return ({'meta[name="theme-color"]':theme,'.ideas':ideas,'.idea-controls':controls})[s]||null},
 querySelectorAll(s){if(s==="#idea-list article")return slides;if(s==='.code[data-lang="bash"], .code[data-lang="prompt"]')return blocks;throw Error(s)},
 createElement(n){assert.equal(n,"button");return el()},head:{append(){throw Error("unexpected script")}}};
 vm.runInNewContext(js,{document,location,window:win,getComputedStyle:()=>({backgroundColor:"#0c0d12"}),getSelection:()=>({selectAllChildren(e){selected=e}}),navigator:{clipboard:{async writeText(s){if(fail)throw Error("mock");copied=s}}},setTimeout(f,ms){assert.equal(ms,2000);timers.push(f)}});
 assert.equal(theme.content,"#0c0d12");assert.equal(controls.hidden,false);
 function check(i){assert.equal(span.textContent,(i+1)+" / 4");slides.forEach((s,j)=>assert.equal(s.hidden,i!==j))}
 assert.equal(ideas["aria-roledescription"],"carousel");check(hash==="#network-iac"?3:0);
 if(hash)return;
 buttons[0].events.click();check(3);buttons[1].events.click();check(0);
 for(const [key,i] of [["ArrowRight",1],["ArrowLeft",0]]){
 let called=false;controls.events.keydown({key,preventDefault(){called=true}});assert(called);check(i)}
 for (const mod of ["altKey","ctrlKey","shiftKey","metaKey"]){
   controls.events.keydown({key:"ArrowRight",[mod]:true,preventDefault(){assert.fail(mod)}});check(0)
 }
 for(const key of ["Tab","Escape","Enter"," "]){controls.events.keydown({key,preventDefault(){assert.fail(key)}});check(0)}
 for(const n of [1,2,3,0]){buttons[1].events.click();check(n)}
 for(const n of [3,2,1,0]){controls.events.keydown({key:"ArrowLeft",preventDefault(){}});check(n)}
 location.hash="#network-iac";win.events.hashchange();check(3);assert(slides[3].scrolled);
 location.hash="#quickstart";win.events.hashchange();check(3);
 for(fail of [false,true])for(const block of blocks){
  const b=block.button;assert.equal(b.type,"button");assert.equal(b["aria-label"],"Copy "+block.label);await b.events.click();assert.equal(b.textContent,fail?"Selected":"Copied");
  assert.equal(fail?selected.textContent:copied,block.code.textContent);assert.equal(b["aria-label"],fail?"Text selected. Copy it with your keyboard.":"Copied");timers.shift()();assert.equal(b["aria-label"],"Copy "+block.label);assert.equal(b.textContent,"Copy")
 }
}
(async()=>{await run("");await run("#ideas");await run("#quickstart");await run("#network-iac");console.log("OK mock DOM, Tab and modifiers ignored, carousel designation after enhancement, accessible button names, JS read from artifact, no script loaded. Four slides, wrap, arrows, fragment at load and change, eight copies + eight selection fallbacks + reset. Static checks for field studies, code excerpts, versions, trace and production controls.");})().catch(e=>{console.error(e);process.exitCode=1});

function testReplay(motion) {
  let notify, watched, plays = 0;
  class IntersectionObserver {
    constructor(update, options) { notify = update; assert.equal(options.threshold, .6); }
    observe(n) { watched = n; }
    unobserve() { watched = null; }
  }
  const cmd = text.match(/class="term-command".*?<code>([^<]+)<[/]code>/)[1];
  const command = {textContent:cmd, replaceChildren(...keys) {
    assert.equal(keys.map(k=>k.textContent).join(""),cmd);
    assert.deepEqual(keys.map(k=>k.pos),[...cmd].map((_,i)=>i));
  }};
  const replay={...el(),hidden:true}, details={open:false};
  const panel={
    querySelector: s=>({".term-command code":command, button:replay, details})[s],
    classList:{add(k){assert.equal(k,"playing");plays++},remove(k){assert.equal(k,"playing")}}
  };
  const document={body:{dataset:{root:"./"}},querySelector:()=>null,
    querySelectorAll:s=>s===".terminal"?[panel]:[],
    createElement(tag){
      assert.equal(tag,"span");
      const key={style:{setProperty(name,i){assert.equal(name,"--pos");key.pos=i}}};
      return key;
    }};
  vm.runInNewContext(js,{document,window:{IntersectionObserver},IntersectionObserver,
    matchMedia:()=>({matches:motion})});
  assert.equal(replay.hidden,!motion);
  if(!motion){assert(!watched);return}
  assert.equal(watched,panel);
  notify([{target:panel,intersectionRatio:.05}]);assert.equal(plays,0);
  notify([{target:panel,intersectionRatio:.8}]);assert.equal(plays,1);assert(!watched);
  details.open=true;replay.events.click();assert(!details.open);assert.equal(plays,2);
}
testReplay(false);
testReplay(true);

// Exercise pointer input on the packaged curves with a deterministic frame clock.
function testStrands() {
  const art = text.match(/<span class="strands" aria-hidden="true">([\s\S]*?)<\/span>/)[1];
  const original = [...art.matchAll(/<path pathLength="1000" d="([^"]+)"/g)].map(m => m[1]);
  assert.equal(original.length, 7);
  for (const d of original) assert.match(d, /^M \d+ \d+ C(?: -?\d+){36}$/);
  const paths = original.map(d => ({...el(), d, getAttribute() {return this.d}}));
  const lights = paths.map(() => el());
  const clone = {classList:{add(name){assert.equal(name,"pulses")}},querySelectorAll:()=>lights};
  const strands = { querySelectorAll:()=>paths, querySelector:()=>({cloneNode:()=>clone}),
    append(item){assert.equal(item,clone)}, getBoundingClientRect:()=>({left:0,top:0,width:1000,height:160}) };
  const motion = {...el(),matches:true};
  const win = {...el(),CSS:{supports:()=>true},matchMedia:()=>motion};
  const values = new Map();
  const panel = {getBoundingClientRect:strands.getBoundingClientRect,
    style:{setProperty:(k,v)=>values.set(k,v),removeProperty:k=>values.delete(k)}};
  const document = {...el(),documentElement:el(),body:{dataset:{root:"./"}},
    querySelector:s=>({".strands":strands})[s]||null,
    querySelectorAll:s=>s.startsWith(".intro")?[panel]:[]};
  let tick, clock = 0;
  vm.runInNewContext(js,{window:win,document,requestAnimationFrame(f){assert(!tick);tick=f;return 1},
    cancelAnimationFrame(){tick=null}});
  function settle(){for(let n=0;tick;n++){assert(n<100);const f=tick;tick=null;f(clock+=16)}}
  function move(pointerType="mouse"){win.events.pointermove({pointerType,clientX:180,clientY:100})}
  const geometry = () => paths.map(p=>p.d);
  move("touch");assert(!tick);
  move();move();settle();assert.notDeepEqual(geometry(),original);
  assert.deepEqual(geometry(),lights.map(p=>p.d));
  assert(!geometry().join("").includes("NaN"));assert(+values.get("--light")>0);
  document.documentElement.events.pointerleave();settle();assert.deepEqual(geometry(),original);
  move();document.hidden=true;document.events.visibilitychange();move();assert(!tick);
  document.hidden=false;document.events.visibilitychange();move();settle();
  motion.matches=false;motion.events.change();move();assert(!tick);
  assert.deepEqual(geometry(),original);assert.equal(values.size,0);
  console.log("OK strand attraction, pulse alignment, settling, touch, page visibility and reduced motion");
}
testStrands();
