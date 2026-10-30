// Packs the starter crate on the page, from the text that the page shows, so
// that Python which ran pasted or linked code never handles the download.
// Entries are stored uncompressed, in path order, with fixed timestamps and
// permissions, so the same files always give the same archive bytes.

const CRC_TABLE = Array.from({ length: 256 }, (_, byte) => {
  let crc = byte;
  for (let bit = 0; bit < 8; bit++) crc = crc & 1 ? 0xedb88320 ^ (crc >>> 1) : crc >>> 1;
  return crc >>> 0;
});

function crc32(bytes) {
  let crc = 0xffffffff;
  for (let index = 0; index < bytes.length; index++) crc = CRC_TABLE[(crc ^ bytes[index]) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

const DOS_DATE_1980_01_01 = (1 << 5) | 1;
const UTF8_NAMES = 0x0800;
const UNIX_FILE_MODE_0644 = 0o644 << 16;
const VERSION_MADE_BY_UNIX = (3 << 8) | 20;

// Returns the ZIP archive of `files` (path to text) under the folder `name`.
export function crateZip(files, name) {
  const encoder = new TextEncoder();
  const entries = Object.keys(files).sort().map((path) => {
    const data = encoder.encode(files[path]);
    return { name: encoder.encode(`${name}/${path}`), data, crc: crc32(data) };
  });
  const localSize = entries.reduce((size, entry) => size + 30 + entry.name.length + entry.data.length, 0);
  const centralSize = entries.reduce((size, entry) => size + 46 + entry.name.length, 0);
  const bytes = new Uint8Array(localSize + centralSize + 22);
  const view = new DataView(bytes.buffer);
  let offset = 0;
  const u16 = (value) => { view.setUint16(offset, value, true); offset += 2; };
  const u32 = (value) => { view.setUint32(offset, value, true); offset += 4; };
  const put = (data) => { bytes.set(data, offset); offset += data.length; };
  // Version needed, flags, method (stored), time, date, CRC-32, and sizes.
  const common = (entry) => {
    u16(20); u16(UTF8_NAMES); u16(0); u16(0); u16(DOS_DATE_1980_01_01);
    u32(entry.crc); u32(entry.data.length); u32(entry.data.length);
    u16(entry.name.length); u16(0);
  };
  for (const entry of entries) {
    entry.offset = offset;
    u32(0x04034b50); common(entry); put(entry.name); put(entry.data);
  }
  for (const entry of entries) {
    u32(0x02014b50); u16(VERSION_MADE_BY_UNIX); common(entry);
    u16(0); u16(0); u16(0); u32(UNIX_FILE_MODE_0644); u32(entry.offset); put(entry.name);
  }
  u32(0x06054b50); u16(0); u16(0); u16(entries.length); u16(entries.length);
  u32(centralSize); u32(localSize); u16(0);
  return bytes;
}
