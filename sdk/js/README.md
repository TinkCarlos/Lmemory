# lmemory (JavaScript / TypeScript)

Ask your [Lmemory](https://github.com/TinkCarlos/Lmemory) memory from Node 18+ and see what it knows,
what is only related, and what it doesn't cover. No dependencies; it speaks MCP to Lmemory's own server.

```js
import { Lmemory } from "lmemory";

const kr = Lmemory.local();                     // starts the local server over stdio (after the one-line install)
const a = await kr.ask("how do we ship a release?");
a.state;       // "direct", "related", "none", or "" if no recognized state is reported
a.page;        // the locked page or best live recall hit
a.how;         // the one-line hint
a.refused;     // the legacy recall refusal flag
a.references;  // separate knowledge-base sources: { page, kb, title, source }
await kr.close();

const team = Lmemory.remote("https://lmemory.example/mcp/team", { token: process.env.LMEMORY_TOKEN });
```

Use `state` to decide how to answer:

- `direct`: answer from the memory page and cite it.
- `related`: read the page before answering. Answer only if it explicitly states the answer; quote the sentence
  and cite its page. Otherwise, say the memory doesn't cover the question.
- `none`: say the memory doesn't cover the question. In strict mode the server also reports related-only memory as `none`.
- `""`: no recognized `memory:` state was reported (for example, by an older server).

`page`, `how`, and `refused` are unchanged: a related result can still have a `page` and `how` with
`refused === false`. That doesn't make it a direct answer.

`references` lists pages from the separate `knowledge_base:` block, with `[]` if there are none.
Cite these as reference sources, not as authority for a decision in your memory. They can be present even when `state` is `none`.

`Lmemory.local({ vault, python, server })` picks another vault, interpreter or server path. Tests:
`node --test test/lmemory.test.js` (runs the real server over stdio and HTTP). Not published to npm yet.
