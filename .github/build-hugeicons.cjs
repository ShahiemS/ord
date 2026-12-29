// Regenerate with the extracted @hugeicons/core-free-icons@4.5.2 npm package:
// node .github/build-hugeicons.cjs /path/to/package
const fs = require('node:fs');
const path = require('node:path');
const source = path.resolve(process.argv[2]);
const meta = JSON.parse(fs.readFileSync(path.join(source, 'package.json'), 'utf8'));
if (meta.name !== '@hugeicons/core-free-icons' || meta.version !== '4.5.2') {
  throw new Error('Expected @hugeicons/core-free-icons@4.5.2');
}
const icons = require(path.join(source, 'dist/cjs/index.js'));
const tags = new Set(['path', 'circle', 'rect', 'ellipse']);
const attrs = new Set(['d', 'stroke', 'strokeLinecap', 'strokeLinejoin', 'strokeWidth',
  'fill', 'cx', 'cy', 'r', 'x', 'y', 'width', 'height', 'rx', 'ry', 'opacity',
  'fillRule', 'clipRule', 'transform']);
const inherited = {stroke: 'currentColor', strokeWidth: '1.5', strokeLinecap: 'round', strokeLinejoin: 'round', fill: 'none'};
const escape = value => String(value).replaceAll('&', '&amp;').replaceAll('"', '&quot;')
  .replaceAll('<', '&lt;').replaceAll('>', '&gt;');
const catalog = {};
for (const name of Object.keys(icons).sort()) {
  if (!/^[A-Za-z][A-Za-z0-9]*Icon$/.test(name)) continue;
  catalog[name] = icons[name].map(([tag, original]) => {
    const attributes = {...original};
    if (!Object.hasOwn(attributes, 'stroke')) attributes.stroke = 'none';
    if (!tags.has(tag)) throw new Error(`Unexpected SVG element: ${tag}`);
    const output = [];
    for (const [key, value] of Object.entries(attributes)) {
      if (key === 'key' || String(value) === inherited[key]) continue;
      if (!attrs.has(key) || /url\s*\(/i.test(String(value))) throw new Error(`Unsafe attribute: ${key}`);
      const attribute = key.replace(/[A-Z]/g, letter => `-${letter.toLowerCase()}`);
      output.push(`${attribute}="${escape(value)}"`);
    }
    return `<${tag} ${output.join(' ')}/>`;
  }).join('');
}
const destination = path.resolve(__dirname, '../src/assets');
fs.writeFileSync(path.join(destination, 'hugeicons.json'), JSON.stringify(catalog) + '\n');
fs.writeFileSync(path.join(destination, 'hugeicons-LICENSE.md'), fs.readFileSync(path.join(source, 'LICENSE.md')));
console.log(`Bundled ${Object.keys(catalog).length} Hugeicons (MIT), version ${meta.version}`);
