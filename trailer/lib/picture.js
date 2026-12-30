// Takes a picture out of a recording, for use on a card.

import { createCanvas, loadImage } from './draw.js';
import { TerminalState } from './terminal.js';

// A white area of this share of the picture is background, not a highlight
const BACKGROUND = 0.002;

/** The last picture that a take shows, with its white background removed, as PNG data */
export async function lastPicture(take) {
  const terminal = new TerminalState(take.size);
  for (const [, output] of take.events) await terminal.write(output);
  const image = await loadImage([...terminal.images.values()].at(-1));
  const canvas = createCanvas(image.width, image.height);
  const context = canvas.getContext('2d');
  context.drawImage(image, 0, 0);
  const pixels = context.getImageData(0, 0, image.width, image.height);
  removeWhite(pixels);
  context.putImageData(pixels, 0, 0);
  return canvas.toBuffer('image/png');
}

/** Makes large white areas transparent, and the pixels at their edges partly so. */
export function removeWhite({ data, width, height }) {
  const darkest = (index) => Math.min(data[index * 4], data[index * 4 + 1], data[index * 4 + 2]);
  const neighbors = (index) => [
    index % width > 0 && index - 1, index % width < width - 1 && index + 1,
    index >= width && index - width, index < width * (height - 1) && index + width,
  ].filter((next) => next !== false);
  const seen = new Uint8Array(width * height);
  const removed = [];
  for (let first = 0; first < seen.length; first += 1) {
    if (seen[first] || darkest(first) < 235) continue;
    seen[first] = 1;
    const area = [first];
    for (let next = 0; next < area.length; next += 1) {
      for (const index of neighbors(area[next])) {
        if (seen[index] || darkest(index) < 235) continue;
        seen[index] = 1;
        area.push(index);
      }
    }
    if (area.length >= seen.length * BACKGROUND) for (const index of area) removed.push(index);
  }
  for (const index of removed) data[index * 4 + 3] = 0;
  // The outline is dark, so what is bright next to the background is a mix of both
  let edge = removed;
  for (let step = 0; step < 3; step += 1) {
    edge = [...new Set(edge.flatMap(neighbors))].filter((index) => data[index * 4 + 3] === 255);
    for (const index of edge) {
      const share = Math.max(1 / 255, 1 - darkest(index) / 255);
      for (let channel = 0; channel < 3; channel += 1) {
        const value = data[index * 4 + channel];
        data[index * 4 + channel] = Math.max(0, Math.round((value - 255 * (1 - share)) / share));
      }
      data[index * 4 + 3] = Math.round(share * 255);
    }
    edge = edge.filter((index) => data[index * 4 + 3] < 255);
  }
}
