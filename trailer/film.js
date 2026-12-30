// The narrated film. See README.md for how a scene is described.

export default {
  file: 'chabeau-trailer.mp4',
  layout: { width: 1920, height: 1080, fps: 60, captionHeight: 150, captionSize: 34, window: { scale: 1, top: 54 } },
  narrator: {
    voice: 'fa4c9eb3dccc4806b382b40d61c6b10a', // Sawyer, an official voice of Fish Audio
    lexicon: { Chabeau: 'SH AE0 B OW1', Hypatia: 'HH AY0 P EY1 SH AH0' },
  },
  scenes: [
    {
      card: {
        top: 220,
        lines: [
          { text: 'Chabeau', size: 104, weight: 800, y: 690, delay: 0.25 },
          { text: 'A chat interface for the terminal', size: 38, y: 770, color: 'muted', delay: 0.6 },
          { text: 'cargo install chabeau', size: 38, weight: 600, y: 870, color: 'accent', at: 'just one command' },
        ],
      },
      say: 'Chabeau is a chat interface for the terminal. It is free, open source, and just one command.',
      lead: 0.8,
    },
    {
      take: 'models',
      say: 'It works with OpenAI, Anthropic, Google Gemini, OpenRouter, and many other providers, or with a model on ' +
        'your own computer. [0.8] To switch models, type to search, [1] and press Enter.',
      cut: [
        { to: 'list', at: 0.8, seconds: 3 },
        { to: 'found', at: 'To switch models', seconds: 2.4 },
        { to: 'end', at: 'press Enter' },
      ],
      hold: 1.5,
      camera: [{ at: 3, look: [18, 3, 76, 18] }, { at: 'press Enter', look: null, seconds: 1.2 }],
      captions: [{ at: 0.4, title: 'Many providers, one interface', keys: ['/model'] }],
    },
    {
      take: 'rich',
      lead: 7,
      say: 'Replies are formatted as they arrive, with tables, links and highlighted code. [2.5] Control B selects a code ' +
        'block, [0.6] so you can copy it, or save it to a file.',
      cut: [
        { to: 'sent', at: 0.4, speed: 1.6 },
        { to: 'select', seconds: 4.5 },
        { to: 'selected', at: 'Control B' },
        { to: 'end', at: 'copy it' },
      ],
      hold: 2.5,
      captions: [
        { at: 0.4, title: 'Tables, code and emoji' },
        { at: 'Control B', title: 'Select a code block', keys: ['Ctrl+B'] },
      ],
    },
    {
      take: 'refine',
      lead: 7,
      say: 'When a reply is almost right, you don’t have to start over. [0.4] Refine rewrites it the way you ask. ' +
        '[4] And Control N applies the same instruction again.',
      cut: [
        { to: 'sent', at: 0.4, speed: 1.6 },
        { to: 'refine', seconds: 1.4 },
        { to: 'refining', at: 'start over', seconds: 2.8 },
        { to: 'again', seconds: 2 },
        { to: 'refined again', at: 'Control N', seconds: 2.4 },
      ],
      hold: 3.5,
      captions: [
        { at: 0.4, title: 'Write a message' },
        { at: 'start over', title: 'Change the last reply', keys: ['/refine'] },
        { at: 'Control N', title: 'And again', keys: ['Ctrl+N'] },
      ],
    },
    {
      take: 'character',
      say: 'Character cards give the model a personality and a background. [0.8] Chabeau reads the widely used version two ' +
        'format. [0.6] This is Hypatia, the astronomer of Alexandria. [1] A persona tells the model who you are. [0.8] ' +
        'Here, you are Calliope, the muse of epic poetry.',
      lexicon: { Calliope: 'K AH0 L AY1 AH0 P IY0' },
      cut: [
        { to: 'list', at: 0.6, seconds: 2.2 },
        { to: 'greeting', at: 'Chabeau reads', seconds: 2.6 },
        { to: 'personas', at: 'A persona tells', seconds: 1.8 },
        { to: 'persona', at: 'you are Calliope', seconds: 2.4 },
        { to: 'sent', speed: 1.3 },
        { to: 'replied', seconds: 2.4 },
      ],
      hold: 6.5,
      camera: [
        { at: 2.4, look: [18, 3, 76, 18] }, { at: 'Chabeau reads', look: null },
        { at: 'the model who', look: [18, 3, 76, 18] }, { at: 'you are Calliope', look: null },
      ],
      captions: [
        { at: 0.4, title: 'Chat with a character', keys: ['/character'] },
        { at: 'A persona tells', title: 'Say who you are', keys: ['/persona'] },
      ],
    },
    {
      take: 'tools',
      lead: 0.8,
      say: 'With built-in tools, a model can read files, run commands, and search the web. [0.8] They are off at first, and ' +
        'by default, Chabeau asks you before it runs one. [3.5] Afterwards, you can inspect what was sent, and what came ' +
        'back.',
      cut: [
        { to: 'sent', at: 0.6, speed: 1.5 },
        { to: 'asked', at: 'by default', seconds: 1 },
        { to: 'allowed', at: 'before it runs one', seconds: 2.4 },
        { to: 'inspect', seconds: 1.4 },
        { to: 'inspected', at: 'you can inspect' },
      ],
      hold: 1,
      tail: 2.5,
      camera: [{ at: 'inspect what', look: [10, 5, 92, 21] }],
      captions: [
        { at: 0.4, title: 'Let the model look things up', keys: ['/tools'] },
        { at: 'by default', title: 'You decide what may run' },
        { at: 'Afterwards', title: 'Inspect every call', keys: ['Ctrl+O'] },
      ],
    },
    {
      take: 'mcp',
      say: 'MCP servers connect Chabeau to other software, [0.4] such as this example of a telescope booking system. [1.5] ' +
        'A server can ask you questions in a form. [5.5] And if you allow it, [0.5] it can use your chat model, [0.4] ' +
        'here to write an announcement.',
      cut: [
        { to: 'sent', at: 0.6, speed: 1.1 },
        { to: 'asked', seconds: 1 },
        { to: 'form', at: 'A server', seconds: 1.6 },
        { to: 'filled', at: 'in a form' },
        { to: 'asked for text', seconds: 2.4 },
        { to: 'allowed text', at: 'here to write', seconds: 1.4 },
        { to: 'replied', seconds: 2.4 },
      ],
      hold: 4.5,
      camera: [{ at: 'questions', look: [5, 5, 102, 15] }, { at: 'And if', look: null }],
      captions: [
        { at: 0.4, title: 'Connect MCP servers', keys: ['/mcp'] },
        { at: 'A server', title: 'Answer their questions in a form' },
        { at: 'And if', title: 'Let them use your model, if you like' },
      ],
    },
    {
      take: 'thinking',
      lead: 4,
      say: 'If a model reasons before it answers, [0.4] you can follow along in a side panel.',
      cut: [{ to: 'sent', at: 0.4, speed: 1.6 }, { to: 'replied', seconds: 4.5 }],
      hold: 4,
      camera: [{ at: 'follow along', look: [66, 0, 46, 14] }, { at: 12.5, look: null }],
      captions: [{ at: 0.4, title: 'Read what the model thinks', keys: ['/thinking'] }],
    },
    {
      take: 'sessions',
      say: 'Save a chat, and continue it another day. [2] Chabeau also shows how many tokens you used, and, if the provider ' +
        'reports it, what they cost.',
      cut: [
        { to: 'list', at: 0.4, seconds: 1.8 },
        { to: 'loaded', seconds: 2.6 },
        { to: 'usage', at: 'Chabeau also', seconds: 1.6 },
      ],
      hold: 1,
      tail: 2,
      camera: [{ at: 'many tokens', look: [10, 5, 92, 21] }],
      captions: [
        { at: 0.4, title: 'Save and continue', keys: ['/save', '/sessions'] },
        { at: 'Chabeau also', title: 'Tokens and costs', keys: ['/usage'] },
      ],
    },
    {
      take: 'themes',
      say: 'Control P finds every command. [1.5] There are ten themes to choose from, and you can also make your own.',
      cut: [
        { to: 'palette', at: 'Control P' },
        { to: 'themes', at: 'There are', seconds: 2.2 },
        { to: 'theme 9', seconds: 7.5 },
      ],
      hold: 1.2,
      captions: [
        { at: 0.3, title: 'Find any command', keys: ['Ctrl+P'] },
        { at: 'There are', title: 'Ten themes', keys: ['/theme'] },
      ],
    },
    {
      take: 'images',
      lead: 1.2,
      say: 'A chat model can also ask an image model for a picture. [3] In terminals that support graphics, it appears right ' +
        'in the conversation.',
      cut: [
        { to: 'sent', at: 0.4, speed: 1.8 },
        { to: 'allowed', seconds: 1.8 },
        { to: 'shown', seconds: 1.6 },
      ],
      hold: 3.5,
      camera: [{ at: 'In terminals', look: [0, 1, 74, 24] }],
      captions: [{ at: 0.4, title: 'Create images in the chat' }],
    },
    {
      take: 'paste',
      lead: 1,
      say: 'You can paste a picture from the clipboard, [0.8] and say what to change. [3.5] An image model then edits it.',
      cut: [
        { to: 'pasted', at: 'paste a picture' },
        { to: 'sent', at: 'say what', speed: 1.2 },
        { to: 'shown', seconds: 4 },
      ],
      hold: 4,
      camera: [{ at: 0.5, look: [0, 23, 103, 6] }, { at: 9.5, look: [0, 4, 60, 22] }],
      captions: [
        { at: 0.4, title: 'Paste an image', keys: ['Ctrl+V'] },
        { at: 'say what', title: 'Describe the change' },
        { at: 'An image model', title: 'Get the edited image' },
      ],
    },
    {
      card: {
        top: 110,
        pictureFrom: 'paste',
        pictureSize: 380,
        lines: [
          { text: 'Chabeau', size: 88, weight: 800, y: 570 },
          { text: 'github.com/permacommons/chabeau', size: 42, weight: 600, y: 672, color: 'accent', delay: 0.5 },
          { text: 'cargo install chabeau', size: 32, y: 738, delay: 0.7 },
          { text: 'Linux · macOS · Windows · Public domain (CC0)', size: 28, y: 822, color: 'muted', delay: 0.9 },
          { text: 'Recorded with version 0.8.0. Replies are real, but waiting times are shortened. Voice: Fish Audio.',
            size: 21, y: 990, color: 'muted', delay: 1.2 },
        ],
      },
      say: 'Chabeau runs on Linux, macOS and Windows. It is in the public domain, and you can find it on GitHub.',
      lead: 1,
      tail: 3.5,
    },
  ],
};
