// Draws a terminal at any scale. Text is drawn from its outlines, so it stays sharp.

import { createCanvas, GlobalFonts, loadImage } from '@napi-rs/canvas';
import { execFileSync } from 'node:child_process';

// Chabeau is told the same size, so that images keep their proportions
export const CELL = { width: 14, height: 28 };
export const FONT = 'JetBrains Mono';
const EMOJI = 'Noto Color Emoji';
const FONT_SIZE = CELL.width / 0.6;
const BASELINE = 0.735;

const PALETTE = [
  '#000000', '#cd3131', '#0dbc79', '#e5e510', '#2472c8', '#bc3fbc', '#11a8cd', '#e5e5e5',
  '#666666', '#f14c4c', '#23d18b', '#f5f543', '#3b8eea', '#d670d6', '#29b8db', '#ffffff',
];

/** Loads the fonts, and fails if the system would use others instead. */
export function loadFonts() {
  for (const family of [FONT, EMOJI, 'DejaVu Sans Mono']) {
    const files = execFileSync('fc-list', [`:family=${family}`, 'file'], { encoding: 'utf8' });
    const paths = files.split('\n').map((line) => line.replace(/:\s*$/, '')).filter(Boolean);
    if (paths.length === 0) throw new Error(`The font ${family} is not installed`);
    for (const path of paths) GlobalFonts.registerFromPath(path);
  }
}

export function font(size, weight = 400, style = 'normal') {
  return `${style} ${weight} ${size}px "${FONT}", "DejaVu Sans Mono", "${EMOJI}"`;
}

const hex = (number) => `#${number.toString(16).padStart(6, '0')}`;

function paletteColor(index) {
  if (index < 16) return PALETTE[index];
  if (index >= 232) return hex((8 + (index - 232) * 10) * 0x010101);
  const level = (value) => (value ? 55 + value * 40 : 0);
  const cube = index - 16;
  return hex((level(Math.floor(cube / 36)) << 16) | (level(Math.floor(cube / 6) % 6) << 8) | level(cube % 6));
}

/** The colors of a cell, or null for the default */
function colors(cell) {
  const pick = (isDefault, isRgb, value) => (isDefault ? null : isRgb ? hex(value) : paletteColor(value));
  const front = pick(cell.isFgDefault(), cell.isFgRGB(), cell.getFgColor());
  const back = pick(cell.isBgDefault(), cell.isBgRGB(), cell.getBgColor());
  return cell.isInverse() ? [back ?? '#000000', front ?? '#e5e5e5'] : [front ?? '#e5e5e5', back];
}

export class TerminalPainter {
  constructor(state) {
    this.state = state;
    this.pictures = new Map();
  }

  /** The color around the text. Chabeau fills the whole screen with that of its theme. */
  background() {
    const cell = this.state.line(0)?.getCell(0);
    return (cell && colors(cell)[1]) ?? '#000000';
  }

  /** Images have to be decoded before they can be drawn. */
  async prepare() {
    for (const [id, data] of this.state.images) {
      if (this.pictures.get(id)?.data !== data) {
        this.pictures.set(id, { data, image: await loadImage(data) });
      }
    }
  }

  /** Draws the terminal with its top left corner at (left, top). */
  draw(context, left, top, scale, cursorOn = true) {
    const { state } = this;
    // Whole pixels leave no gaps between cells
    const x = (column) => Math.round(left + column * CELL.width * scale);
    const y = (row) => Math.round(top + row * CELL.height * scale);
    const background = this.background();
    context.fillStyle = background;
    context.fillRect(x(0), y(0), x(state.columns) - x(0), y(state.rows) - y(0));

    const glyphs = [];
    for (let row = 0; row < state.rows; row += 1) {
      const line = state.line(row);
      let run = null;
      const flush = (end) => {
        if (run?.color && run.color !== background) {
          context.fillStyle = run.color;
          context.fillRect(x(run.start), y(row), x(end) - x(run.start), y(row + 1) - y(row));
        }
      };
      for (let column = 0; column < state.columns; column += 1) {
        const cell = line.getCell(column);
        const [front, back] = colors(cell);
        if (!run || run.color !== back) {
          flush(column);
          run = { color: back, start: column };
        }
        const text = cell.getChars();
        if (cell.getWidth() > 0 && (text.trim() || cell.isUnderline() || cell.isStrikethrough())) {
          glyphs.push({
            text, front, row, column, width: cell.getWidth(), bold: cell.isBold(), italic: cell.isItalic(),
            dim: cell.isDim(), underline: cell.isUnderline(), strike: cell.isStrikethrough(),
          });
        }
      }
      flush(state.columns);
    }

    context.textBaseline = 'alphabetic';
    context.textAlign = 'left';
    const size = FONT_SIZE * scale;
    const cellWidth = CELL.width * scale;
    const cellHeight = CELL.height * scale;
    for (const glyph of glyphs) {
      const glyphLeft = left + glyph.column * cellWidth;
      const glyphTop = top + glyph.row * cellHeight;
      context.fillStyle = glyph.front;
      context.globalAlpha = glyph.dim ? 0.6 : 1;
      if (!drawLines(context, glyph, x, y, scale)) {
        const isEmoji = /\p{Extended_Pictographic}|\p{Regional_Indicator}/u.test(glyph.text) && glyph.width === 2;
        context.font = font(isEmoji ? size * 0.88 : size, glyph.bold ? 700 : 400, glyph.italic ? 'italic' : 'normal');
        const inset = isEmoji ? (cellWidth * 2 - context.measureText(glyph.text).width) / 2 : 0;
        context.fillText(glyph.text, glyphLeft + inset, glyphTop + cellHeight * BASELINE);
      }
      const thickness = Math.max(1, 1.4 * scale);
      const lineWidth = cellWidth * glyph.width;
      if (glyph.underline) context.fillRect(glyphLeft, glyphTop + cellHeight * 0.84, lineWidth, thickness);
      if (glyph.strike) context.fillRect(glyphLeft, glyphTop + cellHeight * 0.5, lineWidth, thickness);
      context.globalAlpha = 1;
    }

    for (const place of state.placements.values()) {
      const { image } = this.pictures.get(place.image);
      const [pictureLeft, pictureTop] = [x(place.column), y(place.row)];
      context.drawImage(
        image, place.x, place.y, place.width ?? image.width, place.height ?? image.height,
        pictureLeft, pictureTop,
        x(place.column + place.columns) - pictureLeft, y(place.row + place.rows) - pictureTop,
      );
    }

    if (state.cursorVisible && cursorOn) {
      const { cursorX, cursorY } = state.term.buffer.active;
      context.fillStyle = cssColor(state.cursorColor) ?? '#e5e5e5';
      context.fillRect(left + cursorX * cellWidth, top + cursorY * cellHeight + scale * 2,
        Math.max(1, 2 * scale), cellHeight - scale * 4);
    }
  }
}

function cssColor(color) {
  const parts = /^rgb:(\w\w)\w*\/(\w\w)\w*\/(\w\w)/.exec(color ?? '');
  return parts ? `#${parts.slice(1).join('')}` : color;
}

// Which sides of the cell a line reaches: left, right, up, down
const LINES = {
  '─': 'lr', '│': 'ud', '┌': 'rd', '┐': 'ld', '└': 'ru', '┘': 'lu', '├': 'rud', '┤': 'lud',
  '┬': 'lrd', '┴': 'lru', '┼': 'lrud',
};
const CORNERS = { '╭': [1, 1], '╮': [-1, 1], '╰': [1, -1], '╯': [-1, -1] };

/** Draws box characters itself, so that lines meet at any scale. */
function drawLines(context, { text, row, column }, x, y, scale) {
  const sides = LINES[text];
  const corner = CORNERS[text];
  if (!sides && !corner) return false;
  const [left, right, top, bottom] = [x(column), x(column + 1), y(row), y(row + 1)];
  const thickness = Math.max(1, Math.round(1.5 * scale));
  const middleX = Math.round((left + right - thickness) / 2);
  const middleY = Math.round((top + bottom - thickness) / 2);
  if (sides) {
    if (sides.includes('l')) context.fillRect(left, middleY, middleX - left + thickness, thickness);
    if (sides.includes('r')) context.fillRect(middleX, middleY, right - middleX, thickness);
    if (sides.includes('u')) context.fillRect(middleX, top, thickness, middleY - top + thickness);
    if (sides.includes('d')) context.fillRect(middleX, middleY, thickness, bottom - middleY);
    return true;
  }
  const [horizontal, vertical] = corner;
  const centerX = middleX + thickness / 2;
  const centerY = middleY + thickness / 2;
  const endX = horizontal > 0 ? right : left;
  const endY = vertical > 0 ? bottom : top;
  context.strokeStyle = context.fillStyle;
  context.lineWidth = thickness;
  context.beginPath();
  context.moveTo(endX, centerY);
  context.arcTo(centerX, centerY, centerX, endY, Math.abs(endX - centerX));
  context.lineTo(centerX, endY);
  context.stroke();
  return true;
}

export { createCanvas, loadImage };
