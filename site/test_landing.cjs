"use strict";
const fs=require("node:fs"), path=require("node:path"), vm=require("node:vm"), assert=require("node:assert/strict");
// Model controls using the built HTML and script. No native focus or rendering.
const root = process.argv[2] || path.join(__dirname, "dist");
const read=f=>fs.readFileSync(path.join(root,f),"utf8"), text=read("index.html");
assert(!/\bid="q"/.test(text));
assert.match(text, /<h1 id="headline">Create better systems\. <em>Faster\.<\/em><\/h1>/);
assert(text.includes("Keep your AI agents aligned with your architecture."));
assert.doesNotMatch(text, /Review less code|What would you|agent did poorly/);
assert(text.indexOf('id="query-title"') > 0 && text.indexOf('id="query-title"') < text.indexOf('id="h-hero"'));
for (const [id, message, verdict] of [["original","finding","FAIL"],["fixed","resolved","PASS"]]) {
  const selected = id==="original" ? " checked" : "";
  assert(text.includes('name="revision" id="'+id+'" aria-describedby="'+message+'"'+selected+'>'));
  assert(text.includes('<label for="'+id+'">'));
  assert(text.includes('<p id="'+message+'"><b>'+verdict+'</b>'));
}
assert(text.includes('href="docs/rules-code.html#queries"'));
assert(text.includes('href="examples/index.html#layers"'));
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
assert(css.includes("(prefers-reduced-motion: no-preference)"));
assert(css.includes("animation: signal 5s linear infinite;"));
const js=read("assets/site.js");
assert(js.includes("search-index") && !js.includes("fetch("));
assert(text.includes('<div class="idea-controls" hidden>'));
assert(!text.includes('aria-roledescription='));
assert.equal((text.match(/type="radio"/g)||[]).length,11);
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
 const blocks=[...text.matchAll(/<div class="code" data-lang="bash"><pre [^>]*aria-label="([^"]+)"><code>([^<]+)<\/code>/g)].map(m=>({append(b){this.button=b},code:{textContent:m[2]},querySelector(n){return n==="pre"?{getAttribute:()=>m[1]}:this.code}}));
 assert.equal(slides.length,4);assert.equal(blocks.length,5);
 assert.match(blocks[0].code.textContent,/brew install matrujillo10\/tools\/siv/);
 assert.match(blocks[1].code.textContent,/sha256sum -c sivlang_0\.1\.1-1_amd64\.deb\.sha256 &amp;&amp;\s+sudo apt install \.\/sivlang_0\.1\.1-1_amd64\.deb/);
 assert.match(blocks[2].code.textContent,/cargo build --locked -p siv-cli --target-dir target/);
 assert(text.includes('href="https://github.com/matrujillo10/siv/releases/tag/v0.1.1"'));
 const buttons=[el(),el()], span=el(), controls={...el(),hidden:true,querySelectorAll:()=>buttons,querySelector:()=>span};
 const ideas=el(), theme=el(), win=el(), location={hash}, timers=[];
 let copied,selected,fail=false;
 const document={body:{dataset:{root:"./"}},querySelector(s){return ({'meta[name="theme-color"]':theme,'.ideas':ideas,'.idea-controls':controls})[s]||null},
 querySelectorAll(s){if(s==="#idea-list article")return slides;if(s==='.code[data-lang="bash"]')return blocks;throw Error(s)},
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
  const b=block.button;assert.equal(b.type,"button");assert.match(b["aria-label"],/^Copy Commands:/);await b.events.click();assert.equal(b.textContent,fail?"Selected":"Copied");
  assert.equal(fail?selected.textContent:copied,block.code.textContent);assert.equal(b["aria-label"],fail?"Commands selected. Copy them with your keyboard.":"Copied");timers.shift()();assert.match(b["aria-label"],/^Copy Commands:/);assert.equal(b.textContent,"Copy")
 }
}
(async()=>{await run("");await run("#ideas");await run("#quickstart");await run("#network-iac");console.log("OK mock DOM, Tab and modifiers ignored, carousel designation after enhancement, accessible button names, JS read from artifact, no script loaded. Four slides, wrap, arrows, fragment at load and change, five copies + five selection fallbacks + reset. Static checks for five radio relationships, CSS selector and details.");})().catch(e=>{console.error(e);process.exitCode=1});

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
