// Runs Chabeau, operates it, and writes down what it prints and when.

import { spawn } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync, chmodSync } from 'node:fs';
import { homedir, hostname, tmpdir, userInfo } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { TerminalState } from './terminal.js';
import { CELL } from './draw.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = join(HERE, '..', '..');
export const SIZE = { columns: 112, rows: 29 };

const KEYS = {
  Enter: '\r', Escape: '\x1b', Tab: '\t', Backspace: '\x7f', Space: ' ', Up: '\x1b[A', Down: '\x1b[B', Right: '\x1b[C', Left: '\x1b[D',
  PageUp: '\x1b[5~', PageDown: '\x1b[6~', Home: '\x1b[H', End: '\x1b[F', 'Alt+Up': '\x1b[1;3A', 'Alt+Enter': '\x1b\r',
};
// Shown while a reply arrives
const BUSY = 'Esc stop';

// Takes are published, so nothing about the computer they were made on may be visible
const PRIVATE = [userInfo().username, homedir(), hostname()];

const sleep = (seconds) => new Promise((resolve) => setTimeout(resolve, seconds * 1000));

function keySequence(name) {
  const control = /^Ctrl\+(.)$/.exec(name);
  if (control) return String.fromCharCode(control[1].toUpperCase().charCodeAt(0) & 31);
  if (KEYS[name]) return KEYS[name];
  if (name.length === 1) return name;
  throw new Error(`Unknown key: ${name}`);
}

/** What a take uses to operate Chabeau. Each action leaves marks that edits refer to. */
export class Driver {
  constructor(state, send, isEliza) {
    this.isEliza = isEliza;
    this.state = state;
    this.send = send;
    this.marks = {};
    this.started = performance.now();
    // The same take always types with the same rhythm
    this.random = 1;
    this.lastKey = 0;
    this.lastBusy = 0;
  }

  now() { return (performance.now() - this.started) / 1000; }
  mark(name) {
    if (name in this.marks) throw new Error(`There are two marks named ${name}`);
    this.marks[name] = this.now();
  }
  pause(seconds) { return sleep(seconds); }
  text() { return this.state.text(); }

  /** Types like a person. In "libr[ay|ary]", the first part is typed, noticed and corrected. */
  async type(text) {
    for (const part of text.split(/(\[[^\]|]+\|[^\]|]+\])/)) {
      const typo = /^\[([^|]+)\|(.+)\]$/.exec(part);
      if (!typo) {
        await this.typeCharacters(part);
        continue;
      }
      await this.typeCharacters(typo[1]);
      await sleep(0.45);
      for (let count = 0; count < typo[1].length; count += 1) {
        this.send(KEYS.Backspace);
        await sleep(0.11);
      }
      await sleep(0.15);
      await this.typeCharacters(typo[2]);
    }
    await sleep(0.5);
  }

  async typeCharacters(text) {
    for (const character of text) {
      this.random = (this.random * 16807) % 2147483647;
      this.send(character);
      await sleep(0.045 + (this.random / 2147483647) * 0.055 + (/[ ,.]/.test(character) ? 0.04 : 0));
    }
  }

  /** Types a message and sends it. ELIZA only understands her own commands, so she gets another text. */
  async ask(message, forEliza) {
    await this.type(this.isEliza ? forEliza : message);
    await this.key('Enter');
  }

  /** Enters text at once, for parts that aren't shown. */
  async paste(text) {
    this.send(`\x1b[200~${text}\x1b[201~`);
    await sleep(0.2);
  }

  async key(name, times = 1, interval = 0.3) {
    for (let count = 0; count < times; count += 1) {
      if (count) await sleep(interval);
      this.lastKey = this.now();
      this.send(keySequence(name));
    }
    await sleep(0.15);
  }

  async waitFor(condition, what, timeout = 90) {
    const deadline = this.now() + timeout;
    const test = typeof condition === 'function' ? condition : (text) => (
      typeof condition === 'string' ? text.includes(condition) : condition.test(text));
    while (!test(this.text())) {
      if (this.exited) throw new Error(`Chabeau exited before ${what ?? condition}:\n${this.text()}`);
      if (this.now() > deadline) throw new Error(`No ${what ?? condition} after ${timeout} s:\n${this.text()}`);
      await sleep(0.03);
    }
  }

  /**
   * Allows a tool call. Commands run with the rights of whoever records, so a take says which
   * ones it expects, and ends if the model asks for anything else.
   */
  async allow(isExpected, mark = 'asked') {
    const question = /Allow [^\n]*\?[^\n]*\n([\s\S]*?)└/;
    await this.waitFor(question, 'question');
    this.mark(mark);
    await sleep(1.4);
    const call = question.exec(this.text())[1].replace(/^│|│$/gm, '').trim();
    if (!isExpected(call)) throw new Error(`The model asked for something unexpected, so the take was ended: ${call}`);
    await this.key('a');
  }

  /** Notes what the screen shows after each output, as a short reply could be missed otherwise. */
  observe() {
    this.leak ??= PRIVATE.find((text) => this.text().includes(text));
    if (this.text().includes(BUSY)) this.lastBusy = this.now();
  }

  /** Waits until the reply to the last message is complete. */
  async reply(timeout = 120) {
    await this.waitFor(() => this.lastBusy > this.lastKey, 'start of a reply', 15);
    await this.waitFor((text) => !text.includes(BUSY) && this.now() - this.lastBusy > 0.5, 'end of the reply', timeout);
  }
}

function config(take, provider) {
  return [
    `default_provider = "${provider.id}"`,
    `theme = "${take.theme ?? 'dark'}"`,
    ...(take.thinking ? ['thinking_panel = true'] : []),
    take.config ?? '',
    '[[custom_providers]]', 'id = "eliza"', 'display_name = "ELIZA"',
    'base_url = "http://localhost:3000/v1"', 'image_protocol = "openai-images"',
  ].join('\n');
}

export async function record(name, take, { binary, provider, onText }) {
  const root = mkdtempSync(join(tmpdir(), 'chabeau-trailer-'));
  const folder = (path) => { mkdirSync(join(root, path), { recursive: true }); return join(root, path); };
  try {
    writeFileSync(join(folder('config'), 'config.toml'), config(take, provider));
    const desk = folder(take.folder ?? 'desk');
    for (const card of take.cards ?? []) cpSync(join(REPO, card), join(folder('config/cards'), card.split('/').pop()));
    for (const [path, content] of Object.entries(take.files ?? {})) {
      mkdirSync(dirname(join(desk, path)), { recursive: true });
      if (content.copy) cpSync(join(REPO, content.copy), join(desk, path));
      else writeFileSync(join(desk, path), content);
    }
    // Stand-ins, so that the clipboard and browser of whoever records are left alone. The
    // clipboard has the picture that the take names.
    const picture = take.clipboard ? join(REPO, take.clipboard) : null;
    const paste = picture ? `[ "$1" = --list-types ] && exec echo image/png\nexec cat '${picture}'` : 'exit 1';
    for (const [tool, script] of Object.entries({
      'wl-paste': paste, 'wl-copy': 'cat > /dev/null', xclip: 'exit 1', xsel: 'exit 1', 'xdg-open': 'exit 0',
    })) {
      writeFileSync(join(folder('bin'), tool), `#!/bin/sh\n${script}\n`);
      chmodSync(join(root, 'bin', tool), 0o755);
    }
    const { PATH, LANG, DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR } = process.env;
    const child = spawn('python3', [
      join(HERE, 'run_in_terminal.py'), SIZE.columns, SIZE.rows, CELL.width, CELL.height,
      binary, '--provider', provider.id, '--model', provider.id === 'eliza' ? 'eliza-1.0' : take.model, ...(take.arguments ?? []),
    ].map(String), {
      cwd: desk,
      stdio: ['pipe', 'pipe', 'inherit'],
      env: {
        // The keychain is found through D-Bus
        LANG, DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR, PATH: `${join(root, 'bin')}:${PATH}`,
        HOME: folder('home'), TERM: 'xterm-256color', COLORTERM: 'truecolor', KITTY_WINDOW_ID: '1',
        CHABEAU_CONFIG_DIR: join(root, 'config'), CHABEAU_DATA_DIR: folder('data'), SHELL: '/bin/bash',
      },
    });
    const state = new TerminalState(SIZE);
    const driver = new Driver(state, (data) => child.stdin.write(data), provider.id === 'eliza');
    const events = [];
    const decoder = new TextDecoder();
    let writing = Promise.resolve();
    child.stdout.on('data', (data) => {
      const text = decoder.decode(data, { stream: true });
      events.push([Number(driver.now().toFixed(4)), text]);
      writing = writing.then(() => state.write(text)).then(() => driver.observe());
    });
    const exit = new Promise((resolve) => { child.on('close', () => { driver.exited = true; resolve(); }); });
    try {
      await driver.waitFor('Chabeau v', 'interface');
      await sleep(0.5);
      await take.run(driver);
      await sleep(0.3);
      driver.mark('end');
    } catch (error) {
      onText?.(state.text());
      throw error;
    } finally {
      child.kill();
      await exit;
      await writing;
    }
    if (driver.leak) throw new Error(`The take ${name} shows "${driver.leak}", so it was not kept`);
    return { name, size: SIZE, marks: driver.marks, events: events.filter(([time]) => time <= driver.marks.end) };
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}
