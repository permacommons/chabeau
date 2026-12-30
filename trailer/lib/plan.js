// Works out when everything in a video happens. The result is plain data for the renderers.

import { TerminalState } from './terminal.js';
import { phraseStart } from './voice.js';

const FADE = 0.3;
// What is left of longer waits, in seconds
const WAIT = 0.7;

/** Finds the times when a take waits: nothing changes but the progress indicator. */
export async function findWaits(take) {
  const terminal = new TerminalState(take.size);
  const waits = [];
  let screen = null;
  let since = 0;
  for (const [time, output] of take.events) {
    await terminal.write(output);
    const now = terminal.text().replace(/^┌ Message.*$/m, '').replace(/^[○◔◑◕●] /gmu, '') + terminal.placements.size;
    if (now === screen) continue;
    if (time - since > WAIT) waits.push([since, time]);
    screen = now;
    since = time;
  }
  return waits;
}

/** Points [share of the step, time of the take] between which a step plays evenly, and its length. */
function playback(from, to, waits) {
  const points = [[0, from]];
  let clock = 0;
  let position = from;
  const play = (until, seconds) => {
    clock += seconds;
    position = until;
    points.push([clock, until]);
  };
  for (const [start, end] of waits) {
    const [first, last] = [Math.max(start, from), Math.min(end, to)];
    if (last - first <= WAIT) continue;
    if (first > position) play(first, first - position);
    play(last, WAIT);
  }
  if (to > position) play(to, to - position);
  return { points: points.map(([time, value]) => [clock ? time / clock : 1, value]), length: clock };
}

/**
 * Times in a scene are seconds from its start, or phrases of its narration.
 *
 * Each step of `cut` plays the take up to a mark: from `at`, or right after the previous step,
 * and in `seconds` or at a `speed`, with waits shortened, or just as it was recorded. Between
 * steps, the picture stands still.
 */
export function planScene(scene, take, voice, waits) {
  const lead = scene.lead ?? 0.5;
  const time = (value) => (typeof value === 'number' ? value : lead + phraseStart(voice.words, value) + (scene.anticipate ?? 0));
  const steps = [];
  let position = take?.marks[scene.from ?? 'start'];
  let clock = 0;
  for (const { to, at, seconds, speed } of scene.cut ?? []) {
    const target = take.marks[to];
    if (target === undefined) throw new Error(`The take ${scene.take} has no mark "${to}"`);
    const wanted = at === undefined ? clock : time(at);
    if (wanted < clock - 0.15) {
      console.warn(`${scene.take ?? scene.card}: "${to}" starts ${(clock - wanted).toFixed(1)} s late`);
    }
    const start = Math.max(clock, wanted);
    const { points, length } = playback(position, target, seconds ?? speed ? waits : []);
    const end = start + (seconds ?? length / (speed ?? 1));
    steps.push({ start, end, points });
    position = target;
    clock = end;
  }
  const spoken = voice ? lead + voice.duration + (scene.tail ?? 0.5) : 0;
  const duration = scene.duration ?? Math.max(clock + (scene.hold ?? 1), spoken);
  if (clock > duration) throw new Error(`The cut of ${scene.take} is longer than its scene`);
  const timed = (list = []) => list.map((entry) => ({ ...entry, at: time(entry.at ?? 0) }));
  const card = scene.card && {
    ...scene.card, lines: scene.card.lines.map((line) => (line.at === undefined ? line : { ...line, delay: time(line.at) })),
  };
  return {
    take: scene.take, card, first: take?.marks[scene.from ?? 'start'], steps, duration, lead, fade: scene.fade ?? FADE,
    camera: timed(scene.camera), captions: timed(scene.captions),
  };
}

/** The moment of the take that is shown at a time of the scene. */
export function takeTime(plan, clock) {
  let result = plan.first;
  for (const { start, end, points } of plan.steps) {
    if (clock < start) break;
    const share = end > start ? Math.min(1, (clock - start) / (end - start)) : 1;
    const next = Math.max(1, points.findIndex(([until]) => until >= share));
    const [[from, first], [to, last]] = [points[next - 1], points[next] ?? points[next - 1]];
    result = to > from ? first + (last - first) * Math.min(1, (share - from) / (to - from)) : last;
  }
  return result;
}
