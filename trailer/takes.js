// What is recorded. Each take is a new start of Chabeau, and can be recorded again on its own.
//
// `mark` names moments for the edits in film.js and loop.js, so they don't depend on how long
// a model took. Texts for ELIZA are for rehearsals with chabeau-server.

const MODEL = 'deepseek/deepseek-v4.1-flash-1214';
const IMAGE_MODEL = 'bytedance-seed/seedream-5-5';

/** A night at a small observatory, in which the cold stops the telescope. */
function telescopeLog() {
  const lines = [];
  for (let minute = 0; minute < 480; minute += 2) {
    const clock = new Date(Date.UTC(2026, 11, 12, 19, minute)).toISOString().slice(0, 16).replace('T', ' ');
    const temperature = (2 - minute / 25 + Math.sin(minute / 17) * 0.4).toFixed(1);
    if (minute % 20 === 0) lines.push(`${clock} INFO  weather: ${temperature} C, wind ${3 + (minute % 7)} km/h`);
    else if (minute > 312 && minute % 6 === 0) lines.push(`${clock} ERROR mount: motor stalled, grease too stiff (${temperature} C)`);
    else if (minute > 280 && minute % 10 === 0) lines.push(`${clock} WARN  mount: motor current high (${temperature} C)`);
    else lines.push(`${clock} INFO  camera: frame ${String(minute / 2).padStart(4, '0')} saved, target M42`);
  }
  return `${lines.join('\n')}\n`;
}

/** Whether a command only searches the log: a pipe of harmless programs, without other files */
function isSearchOfLog(command) {
  const programs = command.replace(/ 2>\/dev\/null/g, '').replace(' ./telescope.log', ' telescope.log').replace(/'[^'$`]*'|"[^"$`]*"/g, 'TEXT').split(/\||\n/);
  return command.includes('telescope.log') && programs.every((program) => /^\s*(grep|head|tail|sort|uniq|wc)( [\w.+-]+)*\s*$/.test(program));
}

export const takes = {
  models: {
    model: MODEL,
    async run(chat) {
      chat.mark('start');
      await chat.type('/model');
      await chat.key('Enter');
      await chat.pause(2.5);
      chat.mark('list');
      await chat.type(chat.isEliza ? 'eliza' : 'gemini 4');
      await chat.pause(0.8);
      chat.mark('found');
      await chat.key('Enter');
      await chat.pause(1.2);
    },
  },

  rich: {
    model: MODEL,
    async run(chat) {
      chat.mark('start');
      await chat.ask('Table of Jupiter’s four largest mo[no|on]s: name (Wikipedia link), emoji, diameter, distance, orbit, known for. ' +
        'Then plot the distances in a few lines of Python. No other text.', '|');
      chat.mark('sent');
      await chat.reply();
      chat.mark('replied');
      await chat.pause(1);
      if (chat.isEliza) { await chat.ask('', '@'); await chat.reply(); }
      chat.mark('select');
      await chat.key('Ctrl+B');
      await chat.pause(1.5);
      chat.mark('selected');
      await chat.key('c');
      await chat.pause(1.2);
    },
  },

  refine: {
    model: MODEL,
    async run(chat) {
      chat.mark('start');
      await chat.ask('Write the invitation for our stargazing evening, Friday at nine, behind the libr[ay|ary]. Three sentences.', '!');
      chat.mark('sent');
      await chat.reply();
      chat.mark('replied');
      await chat.pause(1);
      chat.mark('refine');
      await chat.type('/refine more puns, more emoji');
      await chat.key('Enter');
      chat.mark('refining');
      await chat.reply();
      chat.mark('refined');
      await chat.pause(1);
      chat.mark('again');
      await chat.key('Ctrl+N');
      await chat.reply();
      chat.mark('refined again');
      await chat.pause(1);
    },
  },

  character: {
    model: MODEL,
    cards: ['examples/hypatia.json', 'examples/darwin.json'],
    config: '[[personas]]\nid = "maya"\ndisplay_name = "Maya"\nbio = "Maya runs the stargazing club of a small town. ' +
      'It meets on Fridays, and has twelve members and one small telescope."\n' +
      '[[personas]]\nid = "sam"\ndisplay_name = "Sam"\nbio = "Sam is ten years old and wants to know everything about space."',
    async run(chat) {
      chat.mark('start');
      await chat.type('/character');
      await chat.key('Enter');
      await chat.pause(1);
      chat.mark('list');
      await chat.type('hyp');
      await chat.pause(0.6);
      await chat.key('Enter');
      await chat.pause(1.2);
      chat.mark('greeting');
      await chat.type('/persona');
      await chat.key('Enter');
      await chat.pause(1);
      chat.mark('personas');
      await chat.type('maya');
      await chat.pause(0.6);
      await chat.key('Enter');
      await chat.pause(1.2);
      chat.mark('persona');
      await chat.ask('What should I show my club first? Keep it short.', 'Hello Hypatia');
      chat.mark('sent');
      await chat.reply();
      chat.mark('replied');
      await chat.pause(1);
    },
  },

  tools: {
    model: MODEL,
    folder: 'observatory',
    files: { 'telescope.log': telescopeLog(), 'targets.txt': 'M42 Orion Nebula\nM45 Pleiades\nM31 Andromeda Galaxy\n' },
    config: '[builtin_tools]\nenabled = ["execute_command", "read_file"]',
    async run(chat) {
      chat.mark('start');
      await chat.ask('Use grep once to find warnings and errors in ./telescope.log. What went wrong, in two sentences?',
        'call builtin_execute_command {"command": "grep -vc INFO telescope.log\\ngrep -v INFO telescope.log | head -n 20"}');
      chat.mark('sent');
      await chat.allow(isSearchOfLog);
      chat.mark('allowed');
      await chat.reply();
      chat.mark('replied');
      await chat.pause(1.5);
      chat.mark('inspect');
      await chat.key('Ctrl+O');
      await chat.pause(2);
      chat.mark('inspected');
      await chat.key('Escape');
      await chat.pause(0.5);
    },
  },

  images: {
    model: MODEL,
    config: '[builtin_tools]\nenabled = ["run_prompt"]',
    async run(chat) {
      chat.mark('start');
      await chat.ask(`Use ${IMAGE_MODEL} to paint a small observatory under the Milky Way, in 16:9. Then just say “Done.”`,
        'call builtin_run_prompt {"model": "gpt-image-eliza", "prompt": "an observatory 1536x864"}');
      chat.mark('sent');
      await chat.allow((call) => call.includes(chat.isEliza ? 'eliza' : IMAGE_MODEL));
      chat.mark('allowed');
      await chat.reply(180);
      await chat.pause(1);
      chat.mark('shown');
    },
  },

  // The result is also the picture in the last scene of the videos
  paste: {
    model: MODEL,
    clipboard: 'chabeau-mascot-small.png',
    async run(chat) {
      await chat.paste('/model');
      await chat.key('Enter');
      await chat.pause(3);
      await chat.paste(chat.isEliza ? 'gpt-image' : IMAGE_MODEL);
      await chat.pause(0.5);
      await chat.key('Enter');
      await chat.waitFor('Image description', 'image mode', 10);
      chat.mark('start');
      await chat.key('Ctrl+V');
      await chat.waitFor('[Image #1]', 'pasted image');
      await chat.pause(1.2);
      chat.mark('pasted');
      await chat.ask('Give him a thumbs-up instead of the wave. Keep the rest, and the transparent background.', 'Thumbs up');
      chat.mark('sent');
      await chat.reply(180);
      await chat.pause(1.5);
      chat.mark('shown');
    },
  },

  mcp: {
    model: MODEL,
    folder: 'observatory',
    files: { 'observatory.js': { copy: 'trailer/observatory.js' }, 'package.json': '{ "type": "module" }' },
    config: '[[mcp_servers]]\nid = "observatory"\ndisplay_name = "Observatory"\ntransport = "stdio"\n' +
      'command = "node"\nargs = ["observatory.js"]\nenabled = true',
    async run(chat) {
      await chat.pause(2);
      chat.mark('start');
      await chat.ask('Please book the telescope for Saturday.', 'call book_telescope {"night": "Saturday"}');
      chat.mark('sent');
      await chat.allow((call) => call.includes('Saturday'));
      await chat.waitFor('What to observe', 'form');
      await chat.pause(1.5);
      chat.mark('form');
      await chat.key('Right');
      await chat.pause(0.8);
      await chat.key('Enter');
      await chat.pause(0.5);
      await chat.key('Space');
      await chat.pause(0.5);
      await chat.key('Right');
      await chat.pause(0.3);
      await chat.key('Right');
      await chat.pause(0.3);
      await chat.key('Space');
      await chat.pause(0.6);
      await chat.key('Enter');
      await chat.type('12');
      await chat.key('Enter');
      await chat.pause(1.2);
      chat.mark('filled');
      await chat.key('Enter');
      await chat.allow((call) => call.includes('Announce'), 'asked for text');
      chat.mark('allowed text');
      await chat.reply();
      chat.mark('replied');
      await chat.pause(1.5);
    },
  },

  thinking: {
    model: MODEL,
    thinking: true,
    async run(chat) {
      chat.mark('start');
      await chat.ask('Jupiter is 588 million km away at its closest. How long is the drive at 100 km/h? One sentence.', 'think I like Jupiter');
      chat.mark('sent');
      await chat.reply(180);
      chat.mark('replied');
      await chat.pause(1);
    },
  },

  themes: {
    model: MODEL,
    async run(chat) {
      await chat.paste(chat.isEliza ? '|' : 'List five constellations of the winter sky in a table, with the brightest star, its distance ' +
        'in light years and an emoji. Then one bold sentence on when to look, and a quote about the stars as a block quote.');
      await chat.key('Enter');
      await chat.reply();
      await chat.pause(0.5);
      chat.mark('start');
      await chat.key('Ctrl+P');
      await chat.pause(1);
      chat.mark('palette');
      await chat.type('theme');
      await chat.pause(0.6);
      chat.mark('found');
      await chat.key('Enter');
      await chat.pause(1);
      chat.mark('themes');
      for (let theme = 1; theme < 10; theme += 1) {
        await chat.key('Down');
        await chat.pause(0.8);
        chat.mark(`theme ${theme}`);
      }
    },
  },

  sessions: {
    model: MODEL,
    async run(chat) {
      const message = (text) => chat.paste(chat.isEliza ? 'Hello' : text).then(() => chat.key('Enter')).then(() => chat.reply());
      for (const [name, text] of [
        ['observatory-budget', 'Name three things a small observatory spends money on. One line each.'],
        ['letter-to-the-library', 'Write one sentence thanking a library for lending us its hill.'],
        ['stargazing-evening', 'What should we bring to a stargazing evening in winter? Four short bullet points.'],
      ]) {
        await message(text);
        await chat.paste(`/save ${name}`);
        await chat.key('Enter');
        await chat.pause(0.6);
        await chat.paste('/clear');
        await chat.key('Enter');
        await chat.pause(0.4);
      }
      chat.mark('start');
      await chat.type('/sessions');
      await chat.key('Enter');
      await chat.pause(1.4);
      chat.mark('list');
      await chat.key('Down');
      await chat.pause(0.7);
      await chat.key('Up');
      await chat.pause(0.7);
      await chat.key('Enter');
      await chat.pause(1.2);
      chat.mark('loaded');
      await chat.type('/usage');
      await chat.key('Enter');
      await chat.pause(1.5);
      chat.mark('usage');
    },
  },
};
