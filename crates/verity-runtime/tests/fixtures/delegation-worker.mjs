import { createInterface } from 'node:readline';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';

const scenario = process.argv[2];
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const git = args => {
  const result = spawnSync('git', args, { cwd: process.cwd(), encoding: 'utf8' });
  if (result.status !== 0) throw new Error(result.stderr);
  return result.stdout.trim();
};
const provider = JSON.parse(process.env.VERITY_DESKTOP_PROVIDERS);
if (provider.length !== 1 || provider[0].id !== 'fixture' || process.env.VERITY_DESKTOP_KEY_OTHER || process.env.OPENAI_API_KEY) process.exit(71);
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line);
  if (request.type === 'set_model' || request.type === 'set_thinking_level') emit({ type: 'response', id: request.id, command: request.type, success: true });
  else if (request.type === 'get_state') emit({ type: 'response', id: request.id, command: request.type, success: true, data: { model: { provider: 'fixture', id: scenario === 'wrong-model' ? 'unselected' : 'model' }, thinkingLevel: 'off' } });
  else if (request.type === 'prompt') {
    if (process.env.VERITY_WORKER_MODE === 'audit') {
      emit({ type: 'message_update', delta: 'audit inspected without worker worktree' });
    } else {
      if (process.env.VERITY_WORKTREE !== process.cwd() || !request.message.includes(process.cwd())) process.exit(72);
      if (scenario === 'timeout') { await new Promise(() => {}); }
      if (scenario === 'budget') await new Promise(resolve => setTimeout(resolve, 4500));
      if (scenario === 'crash') process.exit(73);
      mkdirSync('src', { recursive: true });
      writeFileSync('src/value.mjs', 'export const value = 2;\n');
      if (scenario === 'weaken') writeFileSync('tests/value.test.mjs', 'import {test} from "node:test"; test("weakened",()=>{});\n');
      if (scenario === 'delete') rmSync('tests/value.test.mjs');
      if (scenario === 'config') writeFileSync('package.json', '{"type":"commonjs"}\n');
      if (scenario === 'new-config') writeFileSync('tests/conftest.py', 'def pytest_runtest_call(item): pass\n');
      if (scenario === 'out-of-scope') writeFileSync('src/config.rs', 'fn forbidden_change() {}\n');
      if (scenario === 'trailing-project') writeFileSync('gate/tests/control.mjs', 'export {};\n');
      if (scenario === 'trailing-protected') writeFileSync('gate/support/settings.mjs', 'export {};\n');
      if (scenario === 'node-helper') writeFileSync('fixtures/node-helper.mjs', 'export const expected = 2;\n');
      if (scenario === 'python-helper') writeFileSync('suite/fixtures/python_helper.py', 'expected = 2\n');
      if (scenario === 'cargo-helper') writeFileSync('fixtures/support.inc', 'pub fn expected() -> u8 { 2 }\n');
      if (scenario === 'cargo-module') writeFileSync('quality/plain.rs', 'pub fn expected() -> u8 { 2 }\n');
      if (scenario === 'cargo-explicit') writeFileSync('quality/verify.rs', '#[test] fn replacement() {}\n');
      git(['add', '--all']);
      git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-m', 'candidate']);
      const candidate = git(['rev-parse', 'HEAD']);
      if (scenario === 'dirty') writeFileSync('src/value.mjs', 'export const value = 3;\n');
      const submission = scenario === 'malformed' ? 'I completed it' : JSON.stringify({ candidate_commit: scenario === 'wrong-sha' ? '0'.repeat(40) : candidate, summary: 'candidate fixture' });
      emit({ type: 'message_update', delta: submission });
    }
    emit({ type: 'agent_settled' });
  }
}
