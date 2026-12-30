// An MCP server for the videos: it pretends to book a telescope. While it works, it asks the user
// questions in a form ("elicitation"), and the chat model for a text ("sampling").

import { createInterface } from 'node:readline';

const FORM = {
  type: 'object',
  properties: {
    target: {
      type: 'string', title: 'What to observe', default: 'orion',
      oneOf: [{ const: 'orion', title: 'Orion Nebula' }, { const: 'andromeda', title: 'Andromeda Galaxy' }, { const: 'jupiter', title: 'Jupiter' }],
    },
    equipment: {
      type: 'array', title: 'Equipment',
      items: { anyOf: [{ const: 'camera', title: 'Camera' }, { const: 'spectrograph', title: 'Spectrograph' }, { const: 'lamps', title: 'Red lamps' }] },
    },
    guests: { type: 'integer', title: 'Guests', description: 'The dome has room for 30', minimum: 1, maximum: 30 },
    announce: { type: 'boolean', title: 'Announce it', description: 'Put a text on the notice board', default: true },
  },
  required: ['target', 'guests'],
};

const TOOL = {
  name: 'book_telescope',
  title: 'Book the telescope',
  description: 'Books the telescope of the observatory for a night. The observatory asks the user for the details itself.',
  inputSchema: { type: 'object', properties: { night: { type: 'string', description: 'The night, such as "Saturday"' } }, required: ['night'] },
  annotations: { readOnlyHint: false, destructiveHint: false },
};

const sleep = (seconds) => new Promise((resolve) => setTimeout(resolve, seconds * 1000));
const send = (message) => process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', ...message })}\n`);
const waiting = new Map();
let requests = 0;

function request(method, params) {
  requests += 1;
  const id = `observatory-${requests}`;
  send({ id, method, params });
  return new Promise((resolve, reject) => { waiting.set(id, { resolve, reject }); });
}

async function book({ night }, progressToken) {
  const steps = 3;
  const report = async (progress, message) => {
    if (progressToken !== undefined) send({ method: 'notifications/progress', params: { progressToken, progress, total: steps, message } });
    await sleep(1.2);
  };
  const { action, content } = await request('elicitation/create', {
    message: `The telescope is free on ${night} from 21:00 to 01:00.`, requestedSchema: FORM,
  });
  if (action !== 'accept') return 'The user did not book the telescope.';
  const target = FORM.properties.target.oneOf.find((option) => option.const === content.target).title;
  await report(1, 'Checking the weather');
  await report(2, 'Reserving the dome');
  const lines = [`Booked: ${night}, 21:00 to 01:00`, `Target: ${target}`, `Equipment: ${content.equipment?.join(', ') || 'none'}`, `Guests: ${content.guests}`, 'Weather: clear, -4 °C'];
  if (content.announce) {
    const { content: reply } = await request('sampling/createMessage', {
      systemPrompt: 'You write for the notice board of a small observatory. Plain text, no emoji.',
      messages: [{ role: 'user', content: { type: 'text', text: `Announce in one short sentence: ${target}, ${night} at 21:00, ${content.guests} seats.` } }],
      maxTokens: 1000,
    });
    lines.push(`On the notice board: ${[reply].flat().map(({ text }) => text).join('')}`);
  }
  await report(steps, 'Done');
  return lines.join('\n');
}

const methods = {
  initialize: ({ protocolVersion }) => ({
    protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'observatory', title: 'Observatory', version: '1.0.0' },
  }),
  ping: () => ({}),
  'tools/list': () => ({ tools: [TOOL] }),
  'tools/call': async ({ arguments: input, _meta: meta }) => ({ content: [{ type: 'text', text: await book(input, meta?.progressToken) }] }),
};

createInterface({ input: process.stdin }).on('line', async (line) => {
  const { id, method, params, result, error } = JSON.parse(line);
  if (method === undefined) {
    const { resolve, reject } = waiting.get(id);
    waiting.delete(id);
    if (error) reject(new Error(error.message)); else resolve(result);
  } else if (id !== undefined) {
    try {
      if (!methods[method]) send({ id, error: { code: -32601, message: `Unknown method: ${method}` } });
      else send({ id, result: await methods[method](params) });
    } catch (problem) {
      send({ id, result: { content: [{ type: 'text', text: problem.message }], isError: true } });
    }
  }
});
