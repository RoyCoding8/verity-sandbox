import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const runner = fileURLToPath(new URL('../resources/test-node.mjs', import.meta.url));
test('Node events distinguish actual cases, assertion failure, empty, skipped, and forged console reports', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-node-reporter-'));
  const cases = [
    ['pass', "const {test}=require('node:test');test('required',()=>{});", 0, 1],
    ['fail', "const {test}=require('node:test');test('required',()=>{throw Error('counterexample')});", 1, 1],
    ['empty', '', 1, 0],
    ['skip', "const {test}=require('node:test');test.skip('required',()=>{});", 1, 0],
    ['todo', "const {test}=require('node:test');test.todo('required');", 1, 0],
    ['forged', 'console.log(JSON.stringify({executed:99,failed:0,skipped:0,files:[]}));', 1, 0],
    ['after', "const {describe,it,after}=require('node:test');describe('suite',()=>{it('child passes',()=>{});after(()=>{throw Error('TEARDOWN_FAILED')})});", 1, 1],
    ['before', "const {describe,it,before}=require('node:test');describe('suite',()=>{it('child',()=>{});before(()=>{throw Error('SETUP_FAILED')})});", 1, 1],
    ['load', "throw Error('LOAD_FAILED');", 1, 0],
    ['load-after-pass', "const {test}=require('node:test');test('child passes',()=>{});setImmediate(()=>{throw Error('LOAD_AFTER_PASS_FAILED')});", 1, 1],
  ];
  try {
    for (const [name, source, status, count] of cases) {
      const file = path.join(directory, `${name}.cjs`);
      writeFileSync(file, source);
      const environment = { ...process.env };
      delete environment.NODE_TEST_CONTEXT;
      delete environment.NODE_OPTIONS;
      const output = spawnSync(process.execPath, [runner, file], { encoding: 'utf8', env: environment });
      assert.equal(output.status, status, `${name}: ${output.stderr}`);
      const result = JSON.parse(output.stdout);
      assert.equal(result.executed, count, name);
      assert.equal(result.case_ids.length, count || (['skip', 'todo'].includes(name) ? 1 : 0), name);
      if (['fail', 'after', 'before', 'load', 'load-after-pass'].includes(name)) assert.ok(result.failed > 0, name);
      if (['after', 'before', 'load', 'load-after-pass'].includes(name)) assert.match(output.stderr, /FAILED/, name);
      if (status === 0) assert.equal(result.case_ids.length, count);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('unittest case identities survive target grouping, order, and checkout location', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-python-reporter-'));
  const pythonRunner = fileURLToPath(new URL('../resources/test-python.py', import.meta.url));
  const targets = ['left/test_same.py', 'right/test_same.py'];
  const run = (cwd, files) => {
    const output = spawnSync('python', [pythonRunner, 'unittest', ...files], {
      cwd, encoding: 'utf8', env: { ...process.env, PYTHONDONTWRITEBYTECODE: '1' },
    });
    assert.equal(output.status, 0, output.stderr);
    const result = JSON.parse(output.stdout.split('VERITY_RESULT=')[1]);
    assert.equal(result.executed, files.length);
    assert.equal(result.failed, 0);
    assert.equal(result.skipped, 0);
    assert.equal(result.files.length, files.length);
    return result.case_ids.sort();
  };
  try {
    for (const checkout of ['baseline', 'candidate']) {
      for (const target of targets) {
        const file = path.join(directory, checkout, target);
        mkdirSync(path.dirname(file), { recursive: true });
        writeFileSync(file, 'import unittest\nclass Cases(unittest.TestCase):\n    def test_required(self):\n        self.assertEqual(1, 1)\n');
      }
    }
    const baseline = path.join(directory, 'baseline');
    const candidate = path.join(directory, 'candidate');
    const expected = targets.flatMap(target => run(baseline, [target])).sort();
    assert.equal(new Set(expected).size, 2);
    assert.deepEqual(run(candidate, targets), expected);
    assert.deepEqual(run(candidate, [...targets].reverse()), expected);
    assert.deepEqual(run(candidate, targets.map(target => path.join(candidate, target))), expected);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});


test('Node file identity resolves directory aliases and keeps checkout-relative case IDs', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-node-alias-'));
  const environment = { ...process.env };
  delete environment.NODE_TEST_CONTEXT;
  delete environment.NODE_OPTIONS;
  const run = (cwd, files) => {
    const output = spawnSync(process.execPath, [runner, ...files], { cwd, encoding: 'utf8', env: environment });
    assert.equal(output.status, 0, `${output.stderr}\n${output.stdout}`);
    return JSON.parse(output.stdout);
  };
  try {
    for (const checkout of ['baseline', 'candidate']) {
      const root = path.join(directory, checkout);
      mkdirSync(root);
      writeFileSync(path.join(root, 'required.cjs'), "const {test}=require('node:test');test('required',()=>{});");
      writeFileSync(path.join(root, 'empty.cjs'), '');
      const alias = path.join(directory, `${checkout}-alias`);
      symlinkSync(root, alias, process.platform === 'win32' ? 'junction' : 'dir');
      const result = run(alias, [path.join(alias, 'required.cjs')]);
      assert.equal(result.executed, 1);
      assert.deepEqual(result.files, [realpathSync(path.join(root, 'required.cjs'))]);
      assert.deepEqual(result.case_ids, [JSON.stringify(['required.cjs', 'required'])]);
      assert.deepEqual(run(root, ['required.cjs']).case_ids, result.case_ids);
      if (process.platform === 'win32') {
        const namespacedRoot = path.toNamespacedPath(root);
        const namespacedFile = path.toNamespacedPath(path.join(root, 'required.cjs'));
        const canonical = run(namespacedRoot, [namespacedFile]);
        assert.deepEqual(canonical.case_ids, result.case_ids);
        assert.deepEqual(canonical.files, result.files);
      }
      const incomplete = spawnSync(process.execPath, [runner, path.join(alias, 'required.cjs'), path.join(alias, 'empty.cjs')], {
        cwd: alias, encoding: 'utf8', env: environment,
      });
      assert.equal(incomplete.status, 1);
      assert.equal(JSON.parse(incomplete.stdout).executed, 1);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
