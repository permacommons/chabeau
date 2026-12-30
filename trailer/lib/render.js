// Turns a planned edit into a video file. Each scene is drawn by its own process.

import { fork, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createCanvas, loadFonts } from './draw.js';
import { frames } from './scene.js';
import { plain, SAMPLE_RATE } from './voice.js';

const SELF = fileURLToPath(import.meta.url);

function finish(child, name) {
  return new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', (code) => (code === 0 ? resolve() : reject(new Error(`${name} failed (${code})`))));
  });
}

function ffmpeg(args, options = {}) {
  return spawn('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-y', ...args.map(String)], { stdio: ['pipe', 'inherit', 'inherit'], ...options });
}

// Animations are encoded in one piece at the end, so their scenes are kept without loss
const LOSSLESS = ['-c:v', 'libx264rgb', '-qp', 0, '-preset', 'ultrafast'];
const FILM = [
  '-vf', 'scale=out_color_matrix=bt709:out_range=tv,format=yuv420p', '-c:v', 'libx264', '-preset', 'medium', '-crf', 18,
  '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709',
];

/** Draws one scene into a file. */
async function renderScene({ plan, take, layout, picture, lossless, output }) {
  loadFonts();
  const { width, height, fps } = layout;
  const encoder = ffmpeg(['-f', 'rawvideo', '-pix_fmt', 'rgba', '-s', `${width}x${height}`, '-r', fps, '-i', '-',
    ...(lossless ? LOSSLESS : FILM), '-threads', 2, output]);
  const done = finish(encoder, 'ffmpeg');
  for await (const pixels of frames(plan, take, { layout, picture })) {
    if (!encoder.stdin.write(Buffer.from(pixels))) await new Promise((resolve) => { encoder.stdin.once('drain', resolve); });
  }
  encoder.stdin.end();
  await done;
}

export async function render(edit, folder) {
  const parts = join(folder, 'parts', edit.name);
  mkdirSync(parts, { recursive: true });
  const { layout } = edit;
  const isAnimation = edit.file.endsWith('.webp');
  if (edit.narrator) writeFileSync(join(folder, edit.file.replace(/\.\w+$/, '.vtt')), subtitles(edit.scenes, layout.fps));
  // Scenes are kept, and only drawn again if they or the code have changed
  const code = readdirSync(dirname(SELF)).filter((name) => name.endsWith('.js')).sort().map((name) => readFileSync(join(dirname(SELF), name), 'utf8')).join('');
  const jobs = edit.scenes.map(({ plan, take, picture }) => {
    const job = { plan, take, layout, picture, lossless: isAnimation };
    const content = [code, JSON.stringify(job), picture ? readFileSync(picture) : ''];
    const name = content.reduce((hash, part) => hash.update(part), createHash('sha256')).digest('hex').slice(0, 16);
    return { ...job, output: join(parts, `${name}.mkv`) };
  });
  for (const name of readdirSync(parts)) {
    if (!jobs.some(({ output }) => output === join(parts, name))) rmSync(join(parts, name));
  }
  const queue = jobs.filter(({ output }) => !existsSync(output));
  const work = async () => {
    for (let job = queue.shift(); job; job = queue.shift()) {
      const child = fork(SELF, ['scene']);
      const unfinished = job.output.replace('.mkv', '.part.mkv');
      child.send({ ...job, output: unfinished });
      await finish(child, `Scene ${job.plan.take ?? 'card'}`);
      renameSync(unfinished, job.output);
    }
  };
  await Promise.all(Array.from({ length: Math.max(1, Math.floor(availableParallelism() / 2)) }, work));

  const list = join(parts, 'list.txt');
  writeFileSync(list, jobs.map(({ output }) => `file '${output}'\n`).join(''));
  const output = join(folder, edit.file);
  const input = ['-f', 'concat', '-safe', 0, '-i', list];
  if (isAnimation) {
    await finish(ffmpeg([...input, '-c:v', 'libwebp_anim', '-loop', 0, '-quality', edit.quality, '-compression_level', 5, '-pix_fmt', 'yuv420p', output]), 'ffmpeg');
  } else {
    const sound = join(parts, 'voice.pcm');
    writeFileSync(sound, mixVoices(edit.scenes, layout.fps));
    await finish(ffmpeg([...input, '-f', 's16le', '-ar', SAMPLE_RATE, '-ac', 1, '-i', sound,
      '-af', 'loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000', '-c:a', 'aac', '-b:a', '160k', '-ac', 2,
      '-c:v', 'copy', '-movflags', '+faststart', '-shortest', output]), 'ffmpeg');
  }
  console.log(`${output} (${(statSync(output).size / 1e6).toFixed(1)} MB)`);
}

/** Scenes have whole frames, so they last a little shorter or longer than planned. */
function* starts(scenes, fps) {
  let start = 0;
  for (const scene of scenes) {
    yield { ...scene, start };
    start += Math.round(scene.plan.duration * fps) / fps;
  }
  yield { start };
}

function mixVoices(scenes, fps) {
  const placed = [...starts(scenes, fps)];
  const sound = Buffer.alloc(Math.ceil(placed.at(-1).start * SAMPLE_RATE) * 2);
  for (const { voice, plan, start } of placed) {
    if (voice) voice.samples.copy(sound, Math.round((start + plan.lead) * SAMPLE_RATE) * 2);
  }
  return sound;
}

/** The service returns spoken words, such as "built" and "in", so this finds the times of those in the text. */
function withPunctuation(voice) {
  const spoken = [...voice.words];
  return voice.text.split(/\s+/).map((text) => {
    const { start, end } = spoken[0] ?? {};
    const word = { text, start, end };
    for (let heard = ''; heard.length < plain(text).length;) {
      if (spoken.length === 0) throw new Error(`The narration ends before "${text}": ${voice.text}`);
      heard += plain(spoken[0].text);
      word.end = spoken.shift().end;
    }
    return word;
  });
}

/** Subtitles, with one line for each sentence or part of one */
function subtitles(scenes, fps) {
  const stamp = (seconds) => new Date(seconds * 1000).toISOString().slice(11, 23);
  const cues = [];
  for (const { voice, plan, start } of starts(scenes, fps)) {
    if (!voice) continue;
    const words = withPunctuation(voice);
    let line = [];
    words.forEach((word, index) => {
      line.push(word);
      const text = line.map((part) => part.text).join(' ');
      if (/[.!?]$/.test(text) || (/,$/.test(text) && text.length > 40) || text.length > 70 || index === words.length - 1) {
        const offset = start + plan.lead;
        cues.push({ start: offset + line[0].start, end: offset + word.end + 0.2, text });
        line = [];
      }
    });
  }
  const entries = cues.map(({ start, end, text }, index) => (
    `${stamp(start)} --> ${stamp(Math.min(end, cues[index + 1]?.start ?? end))}\n${text}\n`));
  return `WEBVTT\n\n${entries.join('\n')}`;
}

export async function renderStills(edit, times, folder) {
  loadFonts();
  const { layout, scenes } = edit;
  const placed = [...starts(scenes, layout.fps)];
  await Promise.all(times.map(async (time) => {
    const index = placed.findIndex(({ start }, position) => time < (placed[position + 1]?.start ?? Infinity));
    const { plan, take, picture, start } = placed[index];
    if (!plan) throw new Error(`The video ends at ${start.toFixed(1)} s`);
    const frame = Math.round((time - start) * layout.fps);
    // Frames in between are planned, but not drawn
    for await (const pixels of frames(plan, take, { layout, picture, only: frame })) {
      const canvas = createCanvas(layout.width, layout.height);
      const image = canvas.getContext('2d').createImageData(layout.width, layout.height);
      image.data.set(pixels);
      canvas.getContext('2d').putImageData(image, 0, 0);
      const file = join(folder, `${edit.name}-${time}.png`);
      writeFileSync(file, canvas.toBuffer('image/png'));
      console.log(file);
    }
  }));
}

if (process.argv[1] === SELF && process.argv[2] === 'scene') {
  process.once('message', async (job) => {
    try {
      await renderScene(job);
      process.exit(0);
    } catch (error) {
      console.error(error);
      process.exit(1);
    }
  });
}
