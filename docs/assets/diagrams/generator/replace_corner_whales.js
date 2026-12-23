const sharp = require('sharp');
const path = require('path');

const REPO = path.resolve(__dirname, '../../../..');

const CONCEPT_DIAGRAMS = [
  'three-layers',
  'fleet-topology',
  'evidence-protocol',
  'decision-gates',
  'merge-train',
  'attention-budget',
  'reviewed-sha-freshness',
  'liveness-resume',
  'sandbox-profiles',
  'one-router-per-worker',
  'mission-chaining',
  'first-run',
  'mission-map',
  'run-timeline',
  'you-say',
  'negative-control',
  'gates-terminal',
  'artifacts-map',
  'mission-handoffs',
  'proof-ladder',
  'mission-identity',
  'threat-boundaries',
];

// Where the corner to rebuild starts, on the 1600x900 canvas. Some renders drew a larger picture there,
// and in three-layers a bracket ends close to it.
const CORNER = [1466, 806];
const CORNER_OF = {
  'attention-budget': [1446, 794],
  'evidence-protocol': [1446, 794],
  'mission-identity': [1446, 794],
  'reviewed-sha-freshness': [1446, 794],
  'three-layers': [1488, 832],
};
const BLEND = 14; // pixels over which the rebuilt corner fades into the render

function buildMarkSvg(isDark) {
  // 132x92, placed at left=1468, top=808: x_local = x_global - 1468, y_local = y_global - 808
  const blue = isDark ? '#4C8DFF' : '#2F6FEB';
  const constLine = isDark ? '#1E3152' : '#D0DDF2';
  const constDot = isDark ? '#3B6BC4' : '#6A94E0';

  return `<svg xmlns="http://www.w3.org/2000/svg" width="132" height="92" viewBox="0 0 132 92">
  <!-- Faint decorative corner constellation lines -->
  <g stroke="${constLine}" stroke-width="1.2" opacity="0.6">
    <line x1="18" y1="64" x2="52" y2="38" />
    <line x1="52" y1="38" x2="88" y2="70" />
  </g>
  <g fill="${constDot}" opacity="0.6">
    <circle cx="18" cy="64" r="2.2" />
    <circle cx="52" cy="38" r="2.2" />
    <circle cx="88" cy="70" r="2.2" />
  </g>

  <!-- 3-node geometric constellation signature mark -->
  <g stroke="${blue}" stroke-width="1.5" opacity="${isDark ? 0.68 : 0.58}">
    <line x1="64" y1="60" x2="84" y2="46" />
    <line x1="84" y1="46" x2="106" y2="55" />
  </g>
  <g fill="${blue}" opacity="${isDark ? 0.88 : 0.78}">
    <circle cx="64" cy="60" r="2.6" />
    <circle cx="84" cy="46" r="3.1" />
    <circle cx="106" cy="55" r="2.6" />
  </g>
</svg>`;
}

const median = list => list.sort((a, b) => a - b)[list.length >> 1];
const terms = (x, y) => {
  const u = (x - 1465) / 135, v = (y - 800) / 100;
  return [1, u, v, u * v, u * u, v * v];
};

// Least squares for the three colour channels at once, by Gaussian elimination on the normal equations.
function leastSquares(points) {
  const m = Array.from({ length: 6 }, () => new Array(9).fill(0));
  for (const { t, rgb } of points) {
    for (let i = 0; i < 6; i++) {
      for (let j = 0; j < 6; j++) m[i][j] += t[i] * t[j];
      for (let c = 0; c < 3; c++) m[i][6 + c] += t[i] * rgb[c];
    }
  }
  for (let i = 0; i < 6; i++) {
    const best = m.slice(i).reduce((b, row, k) => (Math.abs(row[i]) > Math.abs(m[b][i]) ? k + i : b), i);
    [m[i], m[best]] = [m[best], m[i]];
    for (let r = 0; r < 6; r++) {
      if (r === i) continue;
      const f = m[r][i] / m[i][i];
      for (let c = i; c < 9; c++) m[r][c] -= f * m[i][c];
    }
  }
  return [0, 1, 2].map(c => m.map((row, i) => row[6 + c] / row[i]));
}

// The background behind the corner: a smooth surface fitted to what surrounds it. One sampled pixel is
// not enough. On a line or in a glow it has the wrong colour, and the corner turns into a square.
function fitBackground(data, info, [left, top]) {
  const at = (x, y, c) => data[(y * info.width + x) * info.channels + c];
  const beside = [0, 1, 2].map(c => { // plain background in every diagram, but for a thin line or two
    const strip = [];
    for (let y = 830; y < 896; y++) for (let x = 1390; x < 1440; x++) strip.push(at(x, y, c));
    return median(strip);
  });
  const points = [];
  for (let y = 690; y < info.height; y++) {
    for (let x = 1300; x < info.width; x++) {
      if (x >= left - BLEND && y >= top - BLEND) continue;
      const rgb = [0, 1, 2].map(c => at(x, y, c));
      if (rgb.every((v, c) => Math.abs(v - beside[c]) < 9)) points.push({ t: terms(x, y), rgb });
    }
  }
  const shade = (fit, t, c) => t.reduce((sum, v, i) => sum + v * fit[c][i], 0);
  let fit = leastSquares(points);
  for (let round = 0; round < 4; round++) { // each round leaves out more of the lines, the text and the boxes
    fit = leastSquares(points.filter(p => p.rgb.every((v, c) => Math.abs(v - shade(fit, p.t, c)) < 4)));
  }
  return (x, y, c) => shade(fit, terms(x, y), c);
}

async function processDiagram(filePath, isDark, corner) {
  const { data, info } = await sharp(filePath).removeAlpha().raw().toBuffer({ resolveWithObject: true });
  const background = fitBackground(data, info, corner);
  const [left, top] = corner;
  const ramp = d => { const k = Math.min(1, Math.max(0, d / BLEND + 1)); return k * k * (3 - 2 * k); };
  for (let y = top - BLEND; y < info.height; y++) {
    for (let x = left - BLEND; x < info.width; x++) {
      const share = ramp(x - left) * ramp(y - top);
      for (let c = 0; c < 3; c++) {
        const i = (y * info.width + x) * info.channels + c;
        data[i] = Math.round(share * background(x, y, c) + (1 - share) * data[i]);
      }
    }
  }
  await sharp(data, { raw: { width: info.width, height: info.height, channels: info.channels } })
    .composite([{ input: Buffer.from(buildMarkSvg(isDark)), left: 1468, top: 808 }])
    .jpeg({ quality: 95, mozjpeg: true, chromaSubsampling: '4:4:4' })
    .toFile(filePath);
}

async function main() {
  // All of them, or only the ids named on the command line, such as `you-say merge-train-light`.
  const every = CONCEPT_DIAGRAMS.flatMap(name => [name, `${name}-light`]);
  const ids = process.argv.length > 2 ? process.argv.slice(2) : every;
  const unknown = ids.filter(id => !every.includes(id));
  if (unknown.length) throw new Error(`not a concept diagram: ${unknown.join(', ')}`);
  for (const id of ids) {
    const name = id.replace(/-light$/, '');
    await processDiagram(path.join(REPO, `docs/assets/diagrams/${id}.jpg`), name === id, CORNER_OF[name] || CORNER);
  }
  console.log(`Rebuilt the bottom-right corner, with the 3-node constellation mark, on ${ids.length} concept diagram files.`);
}

main().catch(err => {
  console.error(err);
  process.exit(1);
});
