// Embed assets/shim.js at the top of each HTML surface's <head>.
// Idempotent: strips any previously embedded copy (between the markers)
// before inserting the current shim.js.
const fs = require('fs');
const path = require('path');

const here = path.dirname(__filename);
const assets = path.join(here, '..', 'assets');
const shim = fs.readFileSync(path.join(assets, 'shim.js'), 'utf8');
const block = `<script>\n/* [[shim.js]] */\n${shim}/* [[/shim.js]] */\n</script>`;

for (const file of ['widget.html', 'dashboard.html', 'popover.html']) {
  const p = path.join(assets, file);
  let s = fs.readFileSync(p, 'utf8');
  s = s.replace(/<script>\n\/\* \[\[shim\.js\]\] \*\/[\s\S]*?\/\* \[\[\/shim\.js\]\] \*\/\n<\/script>\n?/, '');
  const anchor = '<meta charset="utf-8" />';
  if (!s.includes(anchor)) throw new Error(file + ': charset anchor not found');
  s = s.replace(anchor, anchor + '\n    ' + block);
  fs.writeFileSync(p, s);
  console.log('embedded shim into', file);
}
