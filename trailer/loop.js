// The short animation without sound, which starts over when it ends. Captions have to explain it.

export default {
  file: 'chabeau-loop.webp',
  layout: { width: 1200, height: 750, fps: 15, captionHeight: 84, captionSize: 27, window: { scale: 0.74, top: 26 } },
  quality: 72,
  scenes: [
    {
      take: 'rich',
      from: 'sent',
      cut: [{ to: 'replied', at: 0.8, seconds: 4 }],
      hold: 3,
      captions: [{ title: 'Chat with AI models in your terminal' }],
    },
    {
      take: 'refine',
      from: 'refine',
      cut: [{ to: 'refining', at: 1.8 }, { to: 'refined', seconds: 1.6 }],
      hold: 3,
      captions: [{ title: 'Change a reply', keys: ['/refine'] }],
    },
    {
      take: 'character',
      cut: [{ to: 'list', at: 0.4 }, { to: 'greeting', seconds: 2.4 }],
      hold: 2.6,
      captions: [{ title: 'Talk to a character', keys: ['/character'] }],
    },
    {
      take: 'tools',
      from: 'sent',
      cut: [{ to: 'asked', at: 0.8, seconds: 1.2 }, { to: 'allowed', at: 3.8, seconds: 0.8 }, { to: 'replied', seconds: 1.4 }],
      hold: 3.2,
      captions: [{ title: 'Use tools, but only with your permission' }],
    },
    {
      take: 'mcp',
      from: 'form',
      cut: [{ to: 'filled', at: 0.8, seconds: 5.2 }, { to: 'asked for text', seconds: 1.6 }],
      hold: 3,
      captions: [
        { title: 'Answer questions from MCP servers', keys: ['/mcp'] },
        { at: 6.8, title: 'Let them use your model, if you like' },
      ],
    },
    {
      take: 'themes',
      from: 'themes',
      cut: [{ to: 'theme 9', at: 0.6, seconds: 6.3 }],
      hold: 1,
      captions: [{ title: 'Pick a theme', keys: ['/theme'] }],
    },
    {
      take: 'paste',
      cut: [{ to: 'pasted', at: 0.8 }, { to: 'sent', speed: 1.3 }, { to: 'shown', seconds: 3 }],
      hold: 3,
      camera: [{ at: 0, look: [0, 23, 103, 6], seconds: 0 }, { at: 7.4, look: [0, 4, 60, 22] }],
      captions: [{ title: 'Paste an image and have it edited', keys: ['Ctrl+V'] }],
    },
    {
      card: {
        top: 200,
        pictureFrom: 'paste',
        pictureSize: 460,
        lines: [
          { text: 'Chabeau', size: 92, weight: 800, y: 780 },
          { text: 'github.com/permacommons/chabeau', size: 44, weight: 600, y: 870, color: 'accent', delay: 0.3 },
        ],
      },
      duration: 4,
    },
  ],
};
