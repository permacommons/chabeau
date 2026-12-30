// Narration from Fish Audio, with the time of each word. Kept until the text or voice changes.

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const URL = 'https://api.fish.audio/v1/tts/stream/with-timestamp';
export const SAMPLE_RATE = 44100;

export const plain = (text) => text.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '');

/** Splits "One. [1.5] Two." into the text to speak, and pauses in seconds after a number of letters. */
export function splitPauses(marked) {
  const pauses = [];
  let text = '';
  for (const part of marked.split(/(\[[\d.]+\] )/)) {
    const pause = /^\[([\d.]+)\] $/.exec(part);
    if (pause) pauses.push({ letters: plain(text).length, seconds: Number(pause[1]) });
    else text += part;
  }
  return { text, pauses };
}

/** Adds silence to samples and moves the words after it. */
export function addPauses({ samples, words }, pauses) {
  const pieces = [];
  let cut = 0;
  let added = 0;
  let letters = 0;
  const moved = words.map((word, index) => {
    const pause = pauses.find((entry) => entry.letters === letters);
    if (pause && index > 0) {
      const middle = Math.round(((words[index - 1].end + word.start) / 2) * SAMPLE_RATE) * 2;
      pieces.push(samples.subarray(cut, middle), Buffer.alloc(Math.round(pause.seconds * SAMPLE_RATE) * 2));
      cut = middle;
      added += pause.seconds;
    }
    letters += plain(word.text).length;
    return { ...word, start: word.start + added, end: word.end + added };
  });
  if (pieces.length !== pauses.length * 2) throw new Error('A pause in the narration is not between two words');
  return { samples: Buffer.concat([...pieces, samples.subarray(cut)]), words: moved };
}

/** Returns { samples, duration, words: [{ text, start, end }] }, with raw 16-bit mono samples. */
export async function narrate(marked, { voice, lexicon, folder, key }) {
  const { text, pauses } = splitPauses(marked);
  const request = {
    text,
    reference_id: voice,
    format: 'pcm',
    sample_rate: SAMPLE_RATE,
    language: 'en',
    pronunciation_dictionary: [{
      items: Object.entries(lexicon).map(([word, value]) => ({ key: word, value, type: 'phoneme' })),
    }],
  };
  const name = createHash('sha256').update(JSON.stringify(request)).digest('hex').slice(0, 16);
  const file = join(folder, `${name}.pcm`);
  const timesFile = join(folder, `${name}.json`);
  if (!existsSync(timesFile)) {
    if (!key) throw new Error('The narration has changed. Set FISH_API_KEY, or name a file with the key with --key-file');
    const response = await fetch(URL, {
      method: 'POST',
      headers: { authorization: `Bearer ${key}`, 'content-type': 'application/json', model: 's3-pro' },
      body: JSON.stringify(request),
    });
    if (!response.ok) throw new Error(`Fish Audio: ${response.status} ${await response.text()}`);
    const audio = [];
    const chunks = new Map(); // Later alignments of a chunk replace earlier ones
    for (const line of (await response.text()).split('\n')) {
      if (!line.startsWith('data:') || !line.includes('{')) continue;
      const event = JSON.parse(line.slice(5));
      if (event.audio_base64) audio.push(Buffer.from(event.audio_base64, 'base64'));
      if (event.alignment) {
        chunks.set(event.chunk_seq, event.alignment.segments.map(({ text: word, start, end }) => ({
          text: word, start: start + event.chunk_audio_offset_sec, end: end + event.chunk_audio_offset_sec,
        })));
      }
    }
    mkdirSync(folder, { recursive: true });
    writeFileSync(file, Buffer.concat(audio));
    writeFileSync(timesFile, JSON.stringify({ text, words: [...chunks.keys()].sort((a, b) => a - b).flatMap((seq) => chunks.get(seq)) }));
  }
  const { words } = JSON.parse(readFileSync(timesFile, 'utf8'));
  const voiced = addPauses({ samples: readFileSync(file), words }, pauses);
  return { text, ...voiced, duration: voiced.samples.length / 2 / SAMPLE_RATE };
}

/** When a phrase is spoken. */
export function phraseStart(words, phrase) {
  const wanted = plain(phrase);
  for (let first = 0; first < words.length; first += 1) {
    let heard = '';
    for (let next = first; next < words.length && heard.length < wanted.length; next += 1) heard += plain(words[next].text);
    if (heard.startsWith(wanted)) return words[first].start;
  }
  throw new Error(`"${phrase}" is not in the narration: ${words.map(({ text }) => text).join(' ')}`);
}
