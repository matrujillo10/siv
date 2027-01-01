'use strict';

const {readFileSync} = require('node:fs');
const {relative, sep} = require('node:path');
const {isBuiltin} = require('node:module');
const {parse} = require('acorn');

function emit(type, id, name, source_file, line) {
  console.log(JSON.stringify({kind: 'entity', type, id, attrs: {name}, source_file, line}));
}

function packageName(specifier) {
  if (!specifier || /^[./#]/.test(specifier) || isBuiltin(specifier)) return;
  const parts = specifier.split('/');
  return parts.slice(0, specifier.startsWith('@') ? 2 : 1).join('/');
}

// Walk syntax only. Never load the application or its dependencies.
function* requireSites(node) {
  if (!node || typeof node.type !== 'string') return;
  if (node.type === 'CallExpression' && node.callee.type === 'Identifier'
      && node.callee.name === 'require' && node.arguments.length === 1) {
    const arg = node.arguments[0];
    if (arg.type === 'Literal' && typeof arg.value === 'string') {
      const name = packageName(arg.value);
      if (name) yield {name, line: node.loc.start.line};
    }
  }
  for (const child of Object.values(node)) {
    if (Array.isArray(child)) {
      for (const item of child) yield* requireSites(item);
    } else {
      yield* requireSites(child);
    }
  }
}

function extract({project_root, targets}) {
  if (targets.length !== 1) throw Error('Expected a single CommonJS package');
  const target = targets[0];
  const files = new Map(target.files.map(file => [
    relative(target.path, file).split(sep).join('/'), file
  ]));
  const source = file => relative(project_root, file).split(sep).join('/');
  const manifest = files.get('package.json');
  if (!manifest || !files.has('index.js')) throw Error('Expected package.json and index.js');
  const {dependencies = {}} = JSON.parse(readFileSync(manifest, 'utf8'));
  if (!dependencies || typeof dependencies !== 'object' || Array.isArray(dependencies)) {
    throw Error('Expected a dependencies object in package.json');
  }
  console.log(JSON.stringify({kind: 'header', schema_version: 1}));
  for (const name of Object.keys(dependencies).sort()) {
    emit('Js.Dependency', 'dep:' + name, name, source(manifest), 1);
  }
  for (const [rel, file] of files) {
    // A pattern without a slash can also match a nested file name.
    if (rel !== 'index.js' && !(rel.startsWith('lib/') && rel.endsWith('.js'))) continue;
    let tree;
    try {
      tree = parse(readFileSync(file, 'utf8'), {ecmaVersion: 2024, locations: true});
    } catch (error) {
      throw Error(source(file) + ': ' + error.message);
    }
    const counts = new Map();
    for (const {name, line} of requireSites(tree)) {
      const ordinal = (counts.get(name) || 0) + 1;
      counts.set(name, ordinal);
      emit('Js.RequireSite', 'load:' + rel + ':' + name + ':' + ordinal, name, source(file), line);
    }
  }
}

try {
  extract(JSON.parse(readFileSync(0, 'utf8')));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
