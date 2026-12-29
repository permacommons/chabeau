// The short animation without sound, which starts over when it ends. Captions have to explain it.

export default {
  file: 'chabeau-loop.webp',
  layout: { width: 1200, height: 750, fps: 15, captionHeight: 84, captionSize: 27, window: { scale: 0.74, top: 26 } },
  quality: 72,
  scenes: [
    {
      take: 'rich',
      from: 'sent',
      cut: [{ to: 'replied', at: 0.6, seconds: 2.8 }],
      hold: 1.6,
      camera: [{ at: 0, look: [0, 0, 84, 25], seconds: 0 }],
      captions: [{ title: 'Chat with AI models in your terminal' }],
    },
    {
      take: 'refine',
      from: 'refine',
      cut: [{ to: 'refining', at: 0.7, seconds: 1.4 }, { to: 'refined', seconds: 1 }],
      hold: 1.8,
      captions: [{ title: 'Change a reply', keys: ['/refine'] }],
    },
    {
      take: 'character',
      cut: [{ to: 'list', at: 0.1, seconds: 0.9 }, { to: 'greeting', seconds: 1.6 }],
      hold: 1.3,
      captions: [{ title: 'Talk to a character', keys: ['/character'] }],
    },
    {
      take: 'tools',
      from: 'sent',
      cut: [{ to: 'allowed', at: 0.3, seconds: 2 }, { to: 'replied', seconds: 1 }],
      hold: 1.8,
      captions: [{ title: 'Use tools, but only with your permission' }],
    },
    {
      take: 'images',
      from: 'allowed 1',
      cut: [
        { to: 'shown 1', at: 0.2, seconds: 1 }, { to: 'sent 2', at: 2.6, seconds: 1.2 }, { to: 'allowed 2', seconds: 0.8 },
        { to: 'shown 2', seconds: 0.8 },
      ],
      hold: 1.8,
      camera: [{ at: 0, look: [0, 0, 84, 25], seconds: 0 }],
      captions: [{ title: 'Create and edit images' }],
    },
    {
      take: 'themes',
      from: 'themes',
      cut: [{ to: 'theme 9', at: 0.4, seconds: 4 }],
      hold: 0.8,
      captions: [{ title: 'Pick a theme', keys: ['/theme'] }],
    },
  ],
};
