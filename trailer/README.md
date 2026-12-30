# Trailer

This makes two videos of Chabeau from the same recordings:

- `chabeau-trailer.mp4`, a narrated film with subtitles in `chabeau-trailer.vtt`
- `chabeau-loop.webp`, a short animation without sound that repeats

The recordings are real: a script operates Chabeau, and saves what it prints and when. The videos
are drawn from that, frame by frame. So text is sharp at any zoom, and timing, narration and
captions can change without recording again.

## Requirements

Linux, Node.js 22 or later, Python 3, `ffmpeg` with `libx264` and `libwebp`, `fontconfig`, and the
fonts JetBrains Mono, DejaVu Sans Mono and Noto Color Emoji. Then run `npm ci` in this folder.

## Recording

```bash
node trailer.js record --eliza                # Rehearse with chabeau-server on port 3000
node trailer.js record --bin path/to/chabeau  # Record everything with OpenRouter
node trailer.js record tools images           # Record only some takes again
```

- For videos to publish, use the binary from the [release](https://github.com/permacommons/chabeau/releases), so that they show what people get. The default is `target/release/chabeau`.
- `takes.js` describes the takes. Settings, files, saved chats and the clipboard are temporary. Only the API key comes from your keychain, for `openrouter` or, in rehearsals, `eliza`.
- `observatory.js` is an MCP server that pretends to book a telescope, for the `mcp` take.
- In typed text, `libr[ay|ary]` is a typo that is noticed and corrected.
- Recording costs a few cents, mostly for the images.
- **Commands run on your computer.** A take only allows the tool calls that it expects, and ends if the model asks for another one. Keep these checks strict.
- A take is not kept if it shows your user name, home folder or host name.
- Models answer differently each time, so look at new takes, and check facts in the replies.

## Editing

`film.js` and `loop.js` describe the videos as a list of scenes:

| Field | Meaning |
| --- | --- |
| `take`, `from` | The recording, and the mark where it starts |
| `say` | The narration. `[1.5]` before a word is a pause in seconds |
| `cut` | Steps that play the recording up to a mark. `at` is when a step starts, `seconds` how long it takes. With `speed`, it takes as long as when it was recorded, divided by that. Both shorten waits for the model |
| `camera` | What to show: `look: [column, row, columns, rows]`, or `null` for the whole window |
| `captions` | The line below the window, with keys or commands |
| `lead`, `tail`, `hold` | Seconds before and after the narration, and after the last step |
| `card` | A picture with text, instead of a recording. `pictureFrom` uses the last picture of a take |
| `lines` | The text of a card. `at` or `delay` say when a line appears |

Times are seconds from the start of the scene, or a phrase from its narration, such as
`at: 'Control N'`. The picture changes when the phrase is spoken.

```bash
node trailer.js plan film          # When scenes start, and which steps are late. Add --steps for all steps
node trailer.js still film 12 27.5 # Save single pictures, at these seconds
node trailer.js render film        # Only draws scenes that have changed. Or: render loop
npm test                           # Check the timing and terminal code
```

Everything is written to `target/trailer`.

## Narration

The voice comes from [Fish Audio](https://fish.audio). Set `FISH_API_KEY`, or name a file with the
key: `--key-file path`. This is only needed when the text or voice has changed. `narrator` in
`film.js` has the voice, and how to pronounce names (or `lexicon` in a scene), in [Arpabet](https://en.wikipedia.org/wiki/ARPABET).

Use designed voices, not imitations of real people, and name the service in the last scene.

## Publishing

To keep this repository small, the videos are not part of it. Add them to the
[website](https://github.com/permacommons/permacommons.org) in `src/videos/chabeau-<version>/`, and
update the links in the main README and on the home page of the website.
