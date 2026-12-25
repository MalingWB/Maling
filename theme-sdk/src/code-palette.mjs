import {
  CODE_TEXT_CONTRAST_RATIO,
  CODE_TOKEN_NAMES,
  CODE_WEAK_CONTRAST_RATIO,
  CODE_WEAK_TOKEN_NAMES,
} from './contract.mjs';

export function themeError(code, detail) { return Object.assign(new Error(`${code}: ${detail}`), { code, detail }); }

export function codeCssVariable(name) {
  if (!CODE_TOKEN_NAMES.includes(name)) throw themeError('theme.package-invalid', `unknown code token ${name}`);
  return `--gb-code-${name.replace(/[A-Z]/gu, (letter) => `-${letter.toLowerCase()}`)}`;
}

// Every code token is body text on the editor surface; `comment` alone may be weakened (>= 3:1).
export function validateCodeContrast(themePackage) {
  for (const [schemeName, scheme] of Object.entries(themePackage.schemes)) {
    const background = scheme.semantic.editor;
    for (const token of CODE_TOKEN_NAMES) {
      const minimum = CODE_WEAK_TOKEN_NAMES.includes(token) ? CODE_WEAK_CONTRAST_RATIO : CODE_TEXT_CONTRAST_RATIO;
      const ratio = contrastRatio(scheme.code[token], background);
      if (ratio < minimum - 1e-9) {
        throw themeError('theme.code-contrast-insufficient', `${themePackage.id}: /schemes/${schemeName}/code/${token} ${scheme.code[token]} on ${background} is ${ratio.toFixed(2)}:1, below ${minimum}:1`);
      }
    }
  }
}

const CODE_DERIVATION_SOURCES = {
  comment: 'mutedForeground', keyword: 'danger', controlKeyword: 'danger', string: 'success', number: 'link',
  constant: 'link', type: 'warning', function: 'running', variable: 'editorForeground', property: 'warning',
  operator: 'editorForeground', punctuation: 'mutedForeground', tagName: 'success', attributeName: 'link',
  regexp: 'success', annotation: 'warning', invalid: 'danger', heading: 'editorForeground', link: 'link',
};

// A package that declares no `code` group gets a palette projected from its semantic tokens, each
// darkened or lightened until it meets the same contrast gate as a hand-authored palette.
export function deriveCodePalette(semantic) {
  const background = parseHexColor(semantic.editor) ? semantic.editor : '#ffffff';
  const lighten = relativeLuminance(parseHexColor(background)) < 0.18;
  const palette = {};
  for (const token of CODE_TOKEN_NAMES) {
    const source = semantic[CODE_DERIVATION_SOURCES[token]] ?? semantic.editorForeground;
    const minimum = CODE_WEAK_TOKEN_NAMES.includes(token) ? CODE_WEAK_CONTRAST_RATIO : CODE_TEXT_CONTRAST_RATIO;
    palette[token] = ensureContrast(source, background, minimum, semantic.editorForeground);
  }
  // Same family as `keyword`, but louder: control flow reads as the strongest token in the file.
  const keyword = parseHexColor(palette.keyword);
  if (keyword) {
    const shifted = rgbToHex(shiftHsl(keyword, (hsl) => ({ ...hsl, l: clamp(hsl.l + (lighten ? 0.12 : -0.12), 0, 1) })));
    palette.controlKeyword = ensureContrast(shifted, background, CODE_TEXT_CONTRAST_RATIO, semantic.editorForeground);
  }
  return palette;
}

function ensureContrast(color, background, minimum, fallback) {
  const rgb = parseHexColor(color) ?? parseHexColor(fallback);
  if (!rgb) return fallback;
  const lighten = relativeLuminance(parseHexColor(background)) < 0.18;
  let candidate = rgb;
  for (let step = 0; step < 40; step += 1) {
    if (contrastRatio(rgbToHex(candidate), background) >= minimum - 1e-9) return rgbToHex(candidate);
    candidate = shiftHsl(candidate, (hsl) => ({ ...hsl, l: clamp(hsl.l + (lighten ? 0.04 : -0.04), 0, 1) }));
  }
  return lighten ? '#ffffff' : '#000000';
}

function parseHexColor(value) {
  if (typeof value !== 'string') return null;
  const match = /^#([0-9a-f]{3}|[0-9a-f]{6})$/iu.exec(value.trim());
  if (!match) return null;
  const hex = match[1].length === 3 ? match[1].split('').map((digit) => digit + digit).join('') : match[1];
  return [0, 2, 4].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16));
}
function rgbToHex(rgb) { return `#${rgb.map((channel) => channel.toString(16).padStart(2, '0')).join('')}`; }
function clamp(value, minimum, maximum) { return Math.min(maximum, Math.max(minimum, value)); }
function relativeLuminance([r, g, b]) {
  const [rr, gg, bb] = [r, g, b].map((channel) => { const c = channel / 255; return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; });
  return 0.2126 * rr + 0.7152 * gg + 0.0722 * bb;
}
export function contrastRatio(a, b) {
  const rgbA = parseHexColor(a); const rgbB = parseHexColor(b);
  if (!rgbA || !rgbB) return Number.POSITIVE_INFINITY;
  const [high, low] = [relativeLuminance(rgbA), relativeLuminance(rgbB)].sort((x, y) => y - x);
  return (high + 0.05) / (low + 0.05);
}
function rgbToHsl([r, g, b]) {
  const rn = r / 255; const gn = g / 255; const bn = b / 255;
  const max = Math.max(rn, gn, bn); const min = Math.min(rn, gn, bn); const l = (max + min) / 2;
  if (max === min) return { h: 0, s: 0, l };
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  const h = max === rn ? (gn - bn) / d + (gn < bn ? 6 : 0) : max === gn ? (bn - rn) / d + 2 : (rn - gn) / d + 4;
  return { h: h / 6, s, l };
}
function hslToRgb({ h, s, l }) {
  if (s === 0) return [Math.round(l * 255), Math.round(l * 255), Math.round(l * 255)];
  const hue = (p, q, t) => { const tt = t < 0 ? t + 1 : t > 1 ? t - 1 : t; if (tt < 1 / 6) return p + (q - p) * 6 * tt; if (tt < 1 / 2) return q; if (tt < 2 / 3) return p + (q - p) * (2 / 3 - tt) * 6; return p; };
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s; const p = 2 * l - q;
  return [hue(p, q, h + 1 / 3), hue(p, q, h), hue(p, q, h - 1 / 3)].map((channel) => Math.round(channel * 255));
}
function shiftHsl(rgb, update) { return hslToRgb(update(rgbToHsl(rgb))); }
