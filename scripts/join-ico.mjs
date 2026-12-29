// Makes one .ico from two: the sizes up to 32 px come from the second file, the others from the first.
import { readFileSync, writeFileSync } from "node:fs";

const HEADER = 6, ENTRY = 16;

function layers(file) {
  const ico = readFileSync(file);
  return Array.from({ length: ico.readUInt16LE(4) }, (_, i) => {
    const entry = ico.subarray(HEADER + i * ENTRY, HEADER + (i + 1) * ENTRY);
    const start = entry.readUInt32LE(12);
    // A width of 0 means 256.
    return { size: entry[0] || 256, entry, data: ico.subarray(start, start + entry.readUInt32LE(8)) };
  });
}

const [large, small, out] = process.argv.slice(2);
const all = [...layers(small).filter((l) => l.size <= 32), ...layers(large).filter((l) => l.size > 32)];
all.sort((a, b) => a.size - b.size);

const header = Buffer.from([0, 0, 1, 0, all.length, 0]);
let start = HEADER + all.length * ENTRY;
const entries = all.map(({ entry, data }) => {
  const moved = Buffer.from(entry);
  moved.writeUInt32LE(start, 12);
  start += data.length;
  return moved;
});
writeFileSync(out, Buffer.concat([header, ...entries, ...all.map((l) => l.data)]));
