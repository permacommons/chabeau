// Draws the frames of a scene: the window with the terminal, captions, and title cards.

import { TerminalState } from './terminal.js';
import { CELL, createCanvas, font, loadImage, TerminalPainter } from './draw.js';
import { takeTime } from './plan.js';

const INK = '#eef3fb';
const MUTED = '#93a4bf';
const ACCENT = '#5fc3ee';
const TITLE_BAR = 34;

const clamp = (value) => Math.min(1, Math.max(0, value));
const ease = (value) => { const t = clamp(value); return t < 0.5 ? 4 * t ** 3 : 1 - ((-2 * t + 2) ** 3) / 2; };
const mix = (from, to, share) => from + (to - from) * share;

/** Yields the pixels of each frame, or of `only` one. */
export async function* frames(plan, take, { layout, picture: pictureFile, only }) {
  const { width, height, fps } = layout;
  const canvas = createCanvas(width, height);
  const context = canvas.getContext('2d');
  const backdrop = drawBackdrop(layout);
  const picture = plan.card === undefined ? undefined : await loadImage(pictureFile);
  const terminal = take && new TerminalState(take.size);
  const painter = take && new TerminalPainter(terminal);
  const surroundings = { canvas: createCanvas(width, height), look: null };
  surroundings.context = surroundings.canvas.getContext('2d');
  // From then on, a card stays the same
  const settled = plan.card && 1 + Math.max(...plan.card.lines.map(({ delay = 0 }) => delay));
  let next = 0;
  let previous = null;
  let pixels;
  for (let frame = 0; frame < Math.round(plan.duration * fps); frame += 1) {
    const clock = frame / fps;
    if (take) {
      const until = takeTime(plan, clock);
      // Output that arrives together belongs to one picture, so don't show a part of it
      while (next < take.events.length && (take.events[next][0] <= until
        || (next > 0 && take.events[next][0] - take.events[next - 1][0] < 0.004 && take.events[next][0] <= until + 0.02))) {
        await terminal.write(take.events[next][1]);
        next += 1;
      }
    }
    if (only !== undefined && frame !== only) continue;
    const view = plan.card === undefined ? camera(plan.camera, clock, take.size, layout) : null;
    const curtain = Math.min(clamp((clock + 1 / fps) / plan.fade), clamp((plan.duration - clock) / plan.fade));
    const captions = plan.captions.map((caption, index) => {
      const gone = plan.captions[index + 1]?.at ?? plan.duration;
      return { caption, shown: Math.min(clamp((clock - caption.at) / 0.35), clamp((gone - clock) / 0.25)) };
    }).filter(({ shown }) => shown > 0);
    const state = JSON.stringify([terminal?.revision, view, curtain, captions.map(({ shown }) => shown), plan.card && Math.min(clock, settled)]);
    if (state !== previous) {
      context.globalAlpha = 1;
      if (plan.card !== undefined) context.drawImage(backdrop, 0, 0);
      if (plan.card === undefined) {
        await painter.prepare();
        // The shadow is slow to draw, but only changes with the camera and the theme
        const look = JSON.stringify([view, painter.background()]);
        if (look !== surroundings.look) {
          surroundings.look = look;
          surroundings.context.drawImage(backdrop, 0, 0);
          drawShadow(surroundings.context, painter.background(), windowBox(view, take.size), view.scale);
        }
        context.drawImage(surroundings.canvas, 0, 0);
        drawWindow(context, painter, view, curtain, take.size, layout);
      } else drawCard(context, plan.card, picture, clock, curtain, layout);
      for (const { caption, shown } of captions) drawCaption(context, caption, shown, layout);
      pixels = canvas.data();
      previous = state;
    }
    yield pixels;
  }
}

function drawBackdrop({ width, height }) {
  const canvas = createCanvas(width, height);
  const context = canvas.getContext('2d');
  const base = context.createLinearGradient(0, 0, width, height);
  base.addColorStop(0, '#13233d');
  base.addColorStop(0.55, '#0e1a2f');
  base.addColorStop(1, '#1d1a33');
  context.fillStyle = base;
  context.fillRect(0, 0, width, height);
  for (const [x, y, radius, color] of [[0.12, 0.05, 0.6, '64,150,214'], [0.95, 0.98, 0.5, '196,62,74']]) {
    const glow = context.createRadialGradient(x * width, y * height, 0, x * width, y * height, radius * width);
    glow.addColorStop(0, `rgba(${color},0.26)`);
    glow.addColorStop(1, `rgba(${color},0)`);
    context.fillStyle = glow;
    context.fillRect(0, 0, width, height);
  }
  return canvas;
}

/** Where the window is. `look` names the cells to show: [column, row, columns, rows]. */
function camera(moves, clock, size, layout) {
  const { width, height, window } = layout;
  const place = (look) => {
    const home = { x: (width - size.columns * CELL.width * window.scale) / 2, y: window.top + TITLE_BAR * window.scale, scale: window.scale };
    if (!look) return home;
    const [column, row, columns, rows] = look;
    const room = height - layout.captionHeight;
    const scale = Math.max(home.scale, Math.min((width * 0.94) / (columns * CELL.width), (room * 0.94) / (rows * CELL.height)));
    const span = (start, length, cell, available, total) => {
      const centered = available / 2 - (start + length / 2) * cell * scale;
      const margin = available * 0.03;
      // Don't show more of the surroundings than needed
      return total * cell * scale > available - margin * 2
        ? Math.min(margin, Math.max(available - margin - total * cell * scale, centered)) : (available - total * cell * scale) / 2;
    };
    return {
      x: span(column, columns, CELL.width, width, size.columns),
      y: span(row, rows, CELL.height, room, size.rows),
      scale,
    };
  };
  let view = place(null);
  for (const { at, look, seconds = 1 } of moves) {
    if (clock < at) break;
    const target = place(look);
    const share = ease((clock - at) / seconds);
    view = { x: mix(view.x, target.x, share), y: mix(view.y, target.y, share), scale: mix(view.scale, target.scale, share) };
  }
  return view;
}

/** Left, top, width and height of the window, with its title bar */
function windowBox({ x, y, scale }, size) {
  const pad = 8 * scale;
  const bar = TITLE_BAR * scale;
  return [x - pad, y - bar, size.columns * CELL.width * scale + pad * 2, size.rows * CELL.height * scale + bar + pad];
}

function drawShadow(context, background, box, scale) {
  context.save();
  context.shadowColor = 'rgba(0,0,0,0.55)';
  context.shadowBlur = 50 * scale;
  context.shadowOffsetY = 18 * scale;
  context.fillStyle = background;
  context.beginPath();
  context.roundRect(...box, 12 * scale);
  context.fill();
  context.restore();
}

function drawWindow(context, painter, { x, y, scale }, curtain, size, layout) {
  const width = size.columns * CELL.width * scale;
  const height = size.rows * CELL.height * scale;
  const pad = 8 * scale;
  const bar = TITLE_BAR * scale;
  const box = windowBox({ x, y, scale }, size);
  const background = painter.background();
  const light = parseInt(background.slice(3, 5), 16) > 128;
  context.save();
  context.beginPath();
  context.roundRect(...box, 12 * scale);
  context.clip();
  context.fillStyle = background;
  context.fillRect(...box);
  context.fillStyle = light ? 'rgba(0,0,0,0.07)' : 'rgba(255,255,255,0.09)';
  context.fillRect(box[0], box[1], box[2], bar - 6 * scale);
  context.fillStyle = light ? 'rgba(0,0,0,0.55)' : 'rgba(255,255,255,0.55)';
  context.font = font(15 * scale, 500);
  context.textAlign = 'center';
  context.textBaseline = 'middle';
  context.fillText('chabeau', x + width / 2, y - bar / 2 - 3 * scale);
  painter.draw(context, x, y, scale);
  if (curtain < 1) {
    context.globalAlpha = 1 - ease(curtain);
    context.fillStyle = background;
    context.fillRect(x - pad, y, width + pad * 2, height + pad);
  }
  context.restore();
  context.save();
  context.strokeStyle = light ? 'rgba(0,0,0,0.25)' : 'rgba(255,255,255,0.16)';
  context.lineWidth = Math.max(1, scale);
  context.beginPath();
  context.roundRect(...box, 12 * scale);
  context.stroke();
  context.restore();
  // Captions stay readable when the window is large
  const fadeTop = layout.height - layout.captionHeight - layout.captionHeight * 0.25;
  const overlap = clamp((y + height - (layout.height - layout.captionHeight)) / (layout.captionHeight * 0.25));
  if (overlap > 0) {
    context.globalAlpha = overlap;
    const shade = context.createLinearGradient(0, fadeTop, 0, layout.height - layout.captionHeight * 0.85);
    shade.addColorStop(0, 'rgba(12,21,38,0)');
    shade.addColorStop(1, 'rgb(12,21,38)');
    context.fillStyle = shade;
    context.fillRect(0, fadeTop, layout.width, layout.height - fadeTop);
    context.globalAlpha = 1;
  }
}

/** A line about what is shown, and the keys or command for it. */
function drawCaption(context, { title, keys = [] }, shown, { width, height, captionHeight, captionSize }) {
  const alpha = ease(shown);
  const middle = height - captionHeight / 2 + (1 - alpha) * captionSize * 0.3;
  context.save();
  context.globalAlpha = alpha;
  context.textBaseline = 'middle';
  context.textAlign = 'left';
  const keySize = captionSize * 0.8;
  const padding = keySize * 0.55;
  context.font = font(keySize, 600);
  const chips = keys.map((label) => ({ label, width: context.measureText(label).width + padding * 2 }));
  context.font = font(captionSize, 600);
  const gap = captionSize * 0.45;
  const total = context.measureText(title).width + chips.reduce((sum, chip) => sum + chip.width + gap, chips.length ? gap : 0);
  let left = (width - total) / 2;
  context.fillStyle = INK;
  context.fillText(title, left, middle);
  left += context.measureText(title).width + gap;
  for (const chip of chips) {
    left += gap;
    const tall = keySize * 1.75;
    context.fillStyle = 'rgba(95,195,238,0.14)';
    context.strokeStyle = 'rgba(95,195,238,0.55)';
    context.lineWidth = Math.max(1, captionSize / 22);
    context.beginPath();
    context.roundRect(left, middle - tall / 2, chip.width, tall, keySize * 0.35);
    context.fill();
    context.stroke();
    context.fillStyle = ACCENT;
    context.font = font(keySize, 600);
    context.fillText(chip.label, left + padding, middle + keySize * 0.04);
    left += chip.width;
  }
  context.restore();
}

/** The opening and closing pictures */
function drawCard(context, card, picture, clock, curtain, { width, height }) {
  const unit = height / 1080;
  context.save();
  context.textAlign = 'center';
  context.textBaseline = 'alphabetic';
  const appear = (delay) => ease((clock - delay) / 0.7) * (card.stays ? 1 : ease(curtain));
  const size = (card.pictureSize ?? 330) * unit;
  const pictureWidth = (picture.width / picture.height) * size;
  context.globalAlpha = appear(0);
  context.drawImage(picture, (width - pictureWidth) / 2, card.top * unit + (1 - appear(0)) * 24 * unit, pictureWidth, size);
  for (const line of card.lines) {
    context.globalAlpha = appear(line.delay ?? 0.25) * (line.opacity ?? 1);
    context.fillStyle = { accent: ACCENT, muted: MUTED }[line.color] ?? INK;
    context.font = font(line.size * unit, line.weight ?? 500);
    context.fillText(line.text, width / 2, line.y * unit);
  }
  context.restore();
}
