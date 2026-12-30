import assert from 'node:assert/strict';
import { test } from 'node:test';
import { findWaits, planScene, takeTime } from '../lib/plan.js';
import { removeWhite } from '../lib/picture.js';
import { TerminalState } from '../lib/terminal.js';
import { addPauses, phraseStart, SAMPLE_RATE, splitPauses } from '../lib/voice.js';

const voice = {
  duration: 3,
  words: [{ text: 'With', start: 0 }, { text: 'built', start: 0.5 }, { text: 'in', start: 0.8 }, { text: 'tools', start: 1 }],
};

test('phrases are found across words and punctuation', () => {
  assert.equal(phraseStart(voice.words, 'built-in tools'), 0.5);
  assert.throws(() => phraseStart(voice.words, 'other'), /not in the narration/);
});

test('steps start at phrases, and the picture stands still in between', () => {
  const take = { marks: { start: 1, sent: 3, end: 5 } };
  const plan = planScene({ take: 'x', lead: 1, cut: [{ to: 'sent', seconds: 1 }, { to: 'end', at: 'tools' }] }, take, voice, []);
  assert.equal(takeTime(plan, 0), 1);
  assert.equal(takeTime(plan, 0.5), 2);
  assert.equal(takeTime(plan, 1.5), 3);
  assert.equal(takeTime(plan, 3), 4);
  assert.equal(takeTime(plan, 9), 5);
});

test('waits are shortened', () => {
  const take = { marks: { start: 0, end: 10.6 } };
  const plan = planScene({ take: 'x', cut: [{ to: 'end', seconds: 2.6 }] }, take, undefined, [[0, 10]]);
  // 0.7 s of waiting and 0.6 s of output, in 2.6 s
  assert.ok(Math.abs(takeTime(plan, 1.4) - 10) < 1e-9);
  assert.ok(Math.abs(takeTime(plan, 2.6) - 10.6) < 1e-9);
});

test('a moving progress indicator is a wait, but new text is not', async () => {
  const events = [[0, 'Hello'], [1, '\x1b[2;1H┌ Message ◑ ─┐'], [2, '\x1b[2;1H┌ Message ● ─┐'], [3, '\x1b[1;1HWorld']];
  assert.deepEqual(await findWaits({ size: { columns: 20, rows: 3 }, events }), [[0, 3]]);
});

test('images are uploaded, placed and deleted, even if a command is split', async () => {
  const terminal = new TerminalState({ columns: 20, rows: 5 });
  const data = Buffer.from('picture').toString('base64');
  const output = `\x1b_Ga=t,f=100,i=7,q=2,m=1;${data.slice(0, 4)}\x1b\\\x1b_Gq=2,m=0;${data.slice(4)}\x1b\\` +
    '\x1b[3;5H\x1b_Ga=p,i=7,p=1,c=8,r=2,C=1,q=2\x1b\\after';
  for (const character of output) await terminal.write(character);
  assert.equal(terminal.images.get('7').toString(), 'picture');
  const { column, row, columns, rows } = terminal.placements.get('7/1');
  assert.deepEqual([column, row, columns, rows], [4, 2, 8, 2]);
  assert.match(terminal.text(), /^ {4}after$/m);
  await terminal.write('\x1b_Ga=d,d=i,i=7,p=1,q=2\x1b\\');
  assert.equal(terminal.placements.size, 0);
  assert.equal(terminal.images.size, 1);
});

test('narration can have pauses', () => {
  const { text, pauses } = splitPauses('Go, [1.5] stop.');
  assert.equal(text, 'Go, stop.');
  const words = [{ text: 'Go', start: 0, end: 1 }, { text: 'stop', start: 2, end: 3 }];
  const { samples, words: moved } = addPauses({ samples: Buffer.alloc(3 * SAMPLE_RATE * 2, 1), words }, pauses);
  assert.equal(samples.length, 4.5 * SAMPLE_RATE * 2);
  assert.deepEqual([samples[SAMPLE_RATE * 2], samples[SAMPLE_RATE * 4], samples[SAMPLE_RATE * 8]], [1, 0, 1]);
  assert.deepEqual(moved.map(({ start }) => start), [0, 3.5]);
  assert.throws(() => addPauses({ samples, words }, [{ letters: 3, seconds: 1 }]), /not between two words/);
});

test('steps can play at a speed', () => {
  const take = { marks: { start: 0, end: 10.7 } };
  const { duration } = planScene({ take: 'x', hold: 0, cut: [{ to: 'end', speed: 2 }] }, take, undefined, [[0, 10]]);
  assert.ok(Math.abs(duration - 0.7) < 1e-9);
});

test('a white background is removed, but not a highlight', () => {
  const [width, height] = [40, 40];
  const data = new Uint8ClampedArray(width * height * 4).fill(255);
  const paint = (from, to, color) => {
    for (let y = from; y < to; y += 1) for (let x = from; x < to; x += 1) data.set([...color, 255], (y * width + x) * 4);
  };
  paint(10, 30, [10, 20, 40]);
  paint(20, 21, [255, 255, 255]);
  removeWhite({ data, width, height });
  const alpha = (x, y) => data[(y * width + x) * 4 + 3];
  assert.deepEqual([alpha(0, 0), alpha(20, 20), alpha(15, 15)], [0, 255, 255]);
});
