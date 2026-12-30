// The state of a terminal: text from xterm.js, and images sent with Kitty's graphics protocol,
// as far as Chabeau uses it.

import headless from '@xterm/headless';
import graphemes from '@xterm/addon-unicode-graphemes';

const GRAPHICS_START = '\x1b_G';
const GRAPHICS_END = '\x1b\\';

export class TerminalState {
  constructor({ columns, rows }) {
    this.columns = columns;
    this.rows = rows;
    this.images = new Map(); // id -> PNG data
    this.placements = new Map(); // "image/placement" -> where it is shown
    this.cursorColor = null;
    this.cursorVisible = true;
    this.revision = 0; // Changes whenever something was written
    this.unfinished = '';
    this.upload = null;
    this.term = new headless.Terminal({ cols: columns, rows, allowProposedApi: true, scrollback: 0 });
    this.term.loadAddon(new graphemes.UnicodeGraphemesAddon());
    const { parser } = this.term;
    parser.registerOscHandler(12, (color) => { this.cursorColor = color; return true; });
    parser.registerOscHandler(112, () => { this.cursorColor = null; return true; });
    for (const [final, visible] of [['h', true], ['l', false]]) {
      parser.registerCsiHandler({ prefix: '?', final }, (params) => {
        if (params.includes(25)) this.cursorVisible = visible;
        return false;
      });
    }
  }

  /** Processes output of the program. Graphics commands may be split over several calls. */
  async write(data) {
    this.revision += 1;
    let rest = this.unfinished + data;
    this.unfinished = '';
    while (rest) {
      const start = rest.indexOf(GRAPHICS_START);
      if (start < 0) {
        // The start of a command may be cut off at the end
        const cut = [2, 1].find((length) => rest.endsWith(GRAPHICS_START.slice(0, length))) ?? 0;
        this.unfinished = rest.slice(rest.length - cut);
        await this.writeText(rest.slice(0, rest.length - cut));
        return;
      }
      await this.writeText(rest.slice(0, start));
      const end = rest.indexOf(GRAPHICS_END, start);
      if (end < 0) {
        this.unfinished = rest.slice(start);
        return;
      }
      this.runGraphics(rest.slice(start + GRAPHICS_START.length, end));
      rest = rest.slice(end + GRAPHICS_END.length);
    }
  }

  writeText(text) {
    return text ? new Promise((resolve) => this.term.write(text, resolve)) : undefined;
  }

  runGraphics(command) {
    const [control, payload = ''] = command.split(';');
    const keys = Object.fromEntries(control.split(',').map((pair) => pair.split('=')));
    if (this.upload || keys.a === 't') {
      this.upload ??= { id: keys.i, chunks: [] };
      this.upload.chunks.push(payload);
      if (keys.m !== '1') {
        this.images.set(this.upload.id, Buffer.from(this.upload.chunks.join(''), 'base64'));
        this.upload = null;
      }
    } else if (keys.a === 'p') {
      const { cursorX, cursorY } = this.term.buffer.active;
      const number = (key) => (keys[key] === undefined ? undefined : Number(keys[key]));
      this.placements.set(`${keys.i}/${keys.p}`, {
        image: keys.i, column: cursorX, row: cursorY, columns: number('c'), rows: number('r'),
        x: number('x') ?? 0, y: number('y') ?? 0, width: number('w'), height: number('h'),
      });
    } else if (keys.a === 'd') {
      for (const name of [...this.placements.keys()]) {
        const [image, placement] = name.split('/');
        if (keys.i && image !== keys.i) continue;
        if (keys.p && placement !== keys.p) continue;
        this.placements.delete(name);
      }
      // A capital letter also deletes the data
      if (keys.d === 'A') this.images.clear();
      if (keys.d === 'I') this.images.delete(keys.i);
    } else {
      throw new Error(`Unknown graphics command: ${control}`);
    }
  }

  line(row) {
    return this.term.buffer.active.getLine(this.term.buffer.active.viewportY + row);
  }

  text() {
    return Array.from({ length: this.rows }, (_, row) => this.line(row).translateToString(true)).join('\n');
  }
}
