import { run } from 'node:test';
import path from 'node:path';

const files = process.argv.slice(2).map(file => path.resolve(file));
const result = { executed: 0, failed: 0, skipped: 0, files: [], case_ids: [] };
const observed = new Set();
const stream = run({ files });
for await (const event of stream) {
  const data = event.data;
  if (event.type === 'test:pass' || event.type === 'test:fail') {
    const synthetic = data.file && data.name === data.file && data.line === 1 && data.column === 1;
    if (synthetic || data.details?.type === 'suite') continue;
    if (data.file) {
      observed.add(path.resolve(data.file));
      result.case_ids.push(JSON.stringify([path.relative(process.cwd(), data.file).split(path.sep).join('/'), data.name]));
    }
    if (data.skip || data.todo) result.skipped++;
    else if (data.details?.type !== 'suite') result.executed++;
    if (event.type === 'test:fail') result.failed++;
  }
  if (event.type === 'test:stdout' || event.type === 'test:stderr') process.stderr.write(data.message);
}
result.files = [...observed];
console.log(JSON.stringify(result));
process.exitCode = result.failed || result.skipped || !result.executed || files.some(file => !observed.has(file)) || new Set(result.case_ids).size !== result.case_ids.length ? 1 : 0;
