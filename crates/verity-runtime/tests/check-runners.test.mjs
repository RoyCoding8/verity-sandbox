import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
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
      if (status === 0) assert.equal(result.case_ids.length, count);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
