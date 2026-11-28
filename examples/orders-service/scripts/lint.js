// Project lint: no console.log in src/, no trailing whitespace.
import { readdirSync, readFileSync } from 'node:fs';
let bad = 0;
for (const f of readdirSync('src')) {
  const lines = readFileSync(`src/${f}`, 'utf8').split('\n');
  lines.forEach((l, i) => {
    if (/console\.log\(/.test(l)) { console.error(`src/${f}:${i + 1} console.log is not allowed in src/ (write to an injected stream)`); bad++; }
    if (/[ \t]+$/.test(l)) { console.error(`src/${f}:${i + 1} trailing whitespace`); bad++; }
  });
}
if (bad) { console.error(`lint: ${bad} problem(s)`); process.exit(1); }
