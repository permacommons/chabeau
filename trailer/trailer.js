#!/usr/bin/env node
// See README.md.

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const REPO = join(dirname(fileURLToPath(import.meta.url)), '..');
export const OUTPUT = join(REPO, 'target', 'trailer');

const commands = {
  async record(names, { eliza, bin }) {
    const { record } = await import('./lib/record.js');
    const { takes } = await import('./takes.js');
    const binary = bin ? resolve(bin) : join(REPO, 'target', 'release', 'chabeau');
    if (!existsSync(binary)) throw new Error('Run `cargo build --release` first, or name another binary with --bin');
    const folder = takesFolder(eliza);
    mkdirSync(folder, { recursive: true });
    const results = await Promise.allSettled((names.length ? names : Object.keys(takes)).map(async (name) => {
      if (!takes[name]) throw new Error(`There is no take named ${name}`);
      const take = await record(name, takes[name], { binary, provider: { id: eliza ? 'eliza' : 'openrouter' } });
      writeFileSync(join(folder, `${name}.json`), JSON.stringify(take));
      console.log(`${name}: ${Object.entries(take.marks).map(([mark, time]) => `${mark} ${time.toFixed(1)}`).join(', ')}`);
    }));
    const errors = results.filter(({ status }) => status === 'rejected');
    if (errors.length) throw new Error(errors.map(({ reason }) => reason.message).join('\n\n'));
  },

  /** Prints when each scene and word happens. */
  async plan([edit], options) {
    const { scenes } = await preparePlans(edit, options);
    let start = 0;
    for (const { plan, voice } of scenes) {
      console.log(`${start.toFixed(1)} ${plan.take ?? 'card'}: ${plan.duration.toFixed(1)} s, ` +
        `cut ends ${(plan.steps.at(-1)?.end ?? 0).toFixed(1)}, voice ends ${voice ? (plan.lead + voice.duration).toFixed(1) : '-'}`);
      if (options.steps) for (const { start: from, end } of plan.steps) console.log(`  ${from.toFixed(1)}-${end.toFixed(1)}`);
      start += plan.duration;
    }
    console.log(`${start.toFixed(1)} end`);
  },

  /** Saves single pictures, to check an edit without rendering it. */
  async still([edit, ...times], options) {
    const { renderStills } = await import('./lib/render.js');
    await renderStills(await preparePlans(edit, options), times.map(Number), OUTPUT);
  },

  async render([edit], options) {
    const { render } = await import('./lib/render.js');
    await render(await preparePlans(edit, options), OUTPUT);
  },
};

async function preparePlans(name, { eliza, 'key-file': keyFile }) {
  if (!['film', 'loop'].includes(name)) throw new Error('Name an edit: film or loop');
  const { default: edit } = await import(`./${name}.js`);
  const { findWaits, planScene } = await import('./lib/plan.js');
  const { narrate } = await import('./lib/voice.js');
  const { lastPicture } = await import('./lib/picture.js');
  const load = (take) => JSON.parse(readFileSync(join(takesFolder(eliza), `${take}.json`), 'utf8'));
  const key = process.env.FISH_API_KEY ?? (keyFile && readFileSync(keyFile, 'utf8').trim());
  const scenes = [];
  // One after the other, as Fish Audio limits parallel requests
  for (const scene of edit.scenes) {
    const take = scene.take && load(scene.take);
    const voice = scene.say && await narrate(scene.say, {
      ...edit.narrator, lexicon: { ...edit.narrator.lexicon, ...scene.lexicon }, key, folder: join(OUTPUT, 'voice'),
    });
    let picture = scene.card && join(REPO, 'chabeau-mascot-small.png');
    if (scene.card?.pictureFrom) {
      picture = join(OUTPUT, `${scene.card.pictureFrom}.png`);
      writeFileSync(picture, await lastPicture(load(scene.card.pictureFrom)));
    }
    scenes.push({ plan: planScene(scene, take, voice, take && await findWaits(take)), take, voice, picture });
  }
  return { ...edit, name, scenes };
}

function takesFolder(eliza) {
  return join(OUTPUT, eliza ? 'rehearsal' : 'takes');
}

const { values, positionals: [command, ...names] } = parseArgs({
  allowPositionals: true,
  options: { eliza: { type: 'boolean' }, steps: { type: 'boolean' }, bin: { type: 'string' }, 'key-file': { type: 'string' } },
});
try {
  if (!commands[command]) throw new Error(`Usage: trailer.js ${Object.keys(commands).join('|')}. See README.md.`);
  await commands[command](names, values);
} catch (error) {
  console.error(`trailer: ${error.message}`);
  process.exitCode = 1;
}
