const fs = require('node:fs');
const path = require('node:path');
fs.mkdirSync('dist-web/vendor', { recursive: true });
for (const file of fs.readdirSync('src/renderer')) {
  if (!/\.(html|css|js)$/.test(file)) continue;
  let content = fs.readFileSync(path.join('src/renderer', file), 'utf8');
  if (file === 'index.html') content = content.replaceAll('../../node_modules/@xterm/xterm/css/xterm.css', 'vendor/xterm.css').replaceAll('../../node_modules/@xterm/xterm/lib/xterm.js', 'vendor/xterm.js').replaceAll('../../node_modules/@xterm/addon-fit/lib/addon-fit.js', 'vendor/addon-fit.js');
  fs.writeFileSync(path.join('dist-web', file), content);
}
for (const [source, dest] of [['@xterm/xterm/css/xterm.css','xterm.css'],['@xterm/xterm/lib/xterm.js','xterm.js'],['@xterm/addon-fit/lib/addon-fit.js','addon-fit.js']]) fs.copyFileSync(path.join('node_modules',source),path.join('dist-web/vendor',dest));
console.log('Desktop frontend built → dist-web');
