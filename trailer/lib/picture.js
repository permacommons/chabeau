// Takes a picture out of a recording, for use on a card.

import { TerminalState } from './terminal.js';

/** The last picture that a take shows, as PNG data */
export async function lastPicture(take) {
  const terminal = new TerminalState(take.size);
  for (const [, output] of take.events) await terminal.write(output);
  return [...terminal.images.values()].at(-1);
}
