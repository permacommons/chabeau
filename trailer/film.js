// The narrated film. See README.md for how a scene is described.

export default {
  file: 'chabeau-trailer.mp4',
  layout: { width: 1920, height: 1080, fps: 60, captionHeight: 150, captionSize: 34, window: { scale: 1, top: 54 } },
  narrator: {
    voice: '8abfa9ebd4c24a3399b68c3cdac8c7b5', // Freya, a designed voice by Fish Audio
    lexicon: { Chabeau: 'SH AE0 B OW1', Hypatia: 'HH AY0 P EY1 SH AH0' },
  },
  scenes: [
    {
      card: {
        top: 220,
        lines: [
          { text: 'Chabeau', size: 104, weight: 800, y: 690, delay: 0.25 },
          { text: 'A chat interface for the terminal', size: 38, y: 770, color: 'muted', delay: 0.6 },
        ],
      },
      say: 'Chabeau is a chat interface for the terminal. It is free, open source, and written in Rust.',
      lead: 0.8,
    },
    {
      take: 'models',
      say: 'It works with OpenAI, Anthropic, Google Gemini, OpenRouter, and many other providers, or with a model on ' +
        'your own computer. To switch models, type to search, and press Enter.',
      cut: [
        { to: 'list', at: 0.6, seconds: 2.4 },
        { to: 'found', at: 'To switch models', seconds: 1.6 },
        { to: 'end', at: 'press Enter' },
      ],
      camera: [{ at: 2.2, look: [18, 3, 76, 18] }, { at: 'press Enter', look: null, seconds: 1.2 }],
      captions: [{ at: 0.4, title: 'Many providers, one interface', keys: ['/model'] }],
    },
    {
      take: 'rich',
      say: 'Replies are formatted as they arrive, with tables, links and highlighted code. Control B selects a code ' +
        'block, so you can copy it, or save it to a file.',
      cut: [
        { to: 'sent', seconds: 2.2 },
        { to: 'select', seconds: 3.7 },
        { to: 'selected', at: 'Control B' },
        { to: 'end', at: 'copy it' },
      ],
      camera: [{ at: 2.4, look: [0, 0, 82, 22] }, { at: 'Control B', look: null }],
      captions: [
        { at: 0.4, title: 'Tables, code and emoji' },
        { at: 'Control B', title: 'Select a code block', keys: ['Ctrl+B'] },
      ],
    },
    {
      take: 'refine',
      say: 'When a reply is almost right, you don’t have to start over. Refine rewrites it the way you ask. ' +
        'And Control N applies the same instruction again.',
      cut: [
        { to: 'sent', seconds: 1.8 },
        { to: 'refine', seconds: 1.1 },
        { to: 'refining', at: 'start over', seconds: 1.6 },
        { to: 'again', seconds: 1.8 },
        { to: 'refined again', at: 'Control N', seconds: 2.2 },
      ],
      hold: 1.8,
      captions: [
        { at: 0.4, title: 'Change the last reply', keys: ['/refine'] },
        { at: 'Control N', title: 'And again', keys: ['Ctrl+N'] },
      ],
    },
    {
      take: 'character',
      say: 'Character cards give the model a personality and a background. Chabeau reads the widely used version two ' +
        'format. This is Hypatia, the astronomer of Alexandria.',
      cut: [
        { to: 'list', at: 0.4, seconds: 1.5 },
        { to: 'greeting', at: 'Chabeau reads', seconds: 2 },
        { to: 'sent', at: 'This is', seconds: 1.8 },
        { to: 'replied', seconds: 2.4 },
      ],
      hold: 1.6,
      camera: [{ at: 1.6, look: [18, 3, 76, 18] }, { at: 'widely used', look: null }],
      captions: [{ at: 0.4, title: 'Chat with a character', keys: ['/character'] }],
    },
    {
      take: 'tools',
      say: 'With built-in tools, a model can read files, run commands, and search the web. They are off at first, and ' +
        'by default, Chabeau asks you before it runs one. Afterwards, you can inspect what was sent, and what came back. ' +
        'MCP servers add more tools.',
      cut: [
        { to: 'sent', at: 0.4, seconds: 2.6 },
        { to: 'allowed', at: 'and by default', seconds: 2.8 },
        { to: 'inspect', seconds: 1.2 },
        { to: 'inspected', at: 'you can inspect' },
        { to: 'end', at: 'MCP servers' },
      ],
      hold: 1.4,
      captions: [
        { at: 0.4, title: 'Let the model look things up', keys: ['/tools'] },
        { at: 'by default', title: 'You decide what may run' },
        { at: 'Afterwards', title: 'Inspect every call', keys: ['Ctrl+O'] },
        { at: 'MCP servers', title: 'Connect MCP servers', keys: ['/mcp'] },
      ],
    },
    {
      take: 'images',
      say: 'A chat model can also ask an image model for a picture. In terminals that support graphics, it appears right ' +
        'in the conversation. And you can keep editing it with words.',
      cut: [
        { to: 'sent 1', seconds: 2.4 },
        { to: 'allowed 1', seconds: 1.8 },
        { to: 'shown 1', seconds: 1.4 },
        { to: 'sent 2', at: 'And you can', seconds: 1.4 },
        { to: 'allowed 2', seconds: 1.4 },
        { to: 'shown 2', seconds: 1.2 },
      ],
      hold: 2.4,
      camera: [{ at: 'In terminals', look: [0, 1, 74, 24] }],
      captions: [
        { at: 0.4, title: 'Create images in the chat' },
        { at: 'And you can', title: 'And edit them' },
      ],
    },
    {
      take: 'thinking',
      say: 'If a model reasons before it answers, you can follow along in a side panel.',
      cut: [{ to: 'sent', seconds: 1.4 }, { to: 'replied', seconds: 3.4 }],
      hold: 1.5,
      captions: [{ at: 0.3, title: 'Read what the model thinks', keys: ['/thinking'] }],
    },
    {
      take: 'sessions',
      say: 'Save a chat, and continue it another day. Chabeau also shows how many tokens you used, and, if the provider ' +
        'reports it, what they cost.',
      cut: [
        { to: 'list', at: 0, seconds: 1.4 },
        { to: 'loaded', seconds: 2 },
        { to: 'usage', at: 'Chabeau also', seconds: 1.4 },
      ],
      hold: 1,
      camera: [{ at: 'how many', look: [10, 5, 92, 21] }],
      captions: [
        { at: 0.3, title: 'Save and continue', keys: ['/save', '/sessions'] },
        { at: 'Chabeau also', title: 'Tokens and costs', keys: ['/usage'] },
      ],
    },
    {
      take: 'themes',
      say: 'Control P finds every command. There are ten themes to choose from, and you can also make your own.',
      cut: [
        { to: 'palette', at: 'Control P' },
        { to: 'themes', at: 'There are', seconds: 1.5 },
        { to: 'theme 9', seconds: 5 },
      ],
      hold: 1,
      captions: [
        { at: 0.3, title: 'Find any command', keys: ['Ctrl+P'] },
        { at: 'There are', title: 'Ten themes', keys: ['/theme'] },
      ],
    },
    {
      card: {
        top: 130,
        lines: [
          { text: 'Chabeau', size: 88, weight: 800, y: 570 },
          { text: 'github.com/permacommons/chabeau', size: 42, weight: 600, y: 672, color: 'accent', delay: 0.5 },
          { text: 'cargo install chabeau', size: 32, y: 738, delay: 0.7 },
          { text: 'Linux · macOS · Windows · Public domain (CC0)', size: 28, y: 822, color: 'muted', delay: 0.9 },
          { text: 'Recorded with version 0.8.0. Replies are real, but waiting times are shortened. The voice is synthetic.',
            size: 21, y: 990, color: 'muted', delay: 1.2 },
        ],
      },
      say: 'Chabeau runs on Linux, macOS and Windows. It is in the public domain, and you can find it on GitHub.',
      tail: 3,
    },
  ],
};
