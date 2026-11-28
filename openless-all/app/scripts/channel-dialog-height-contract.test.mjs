import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const app = new URL('../', import.meta.url);
const dialogCss = (await readFile(new URL('src/ui/overlays/dialog.css', app), 'utf8')).replace(
  /\r\n/g,
  '\n',
);
const globalCss = (await readFile(new URL('src/styles/global.css', app), 'utf8')).replace(
  /\r\n/g,
  '\n',
);

function ruleBody(css, selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`));
  assert(match, `expected CSS rule for ${selector}`);
  return match[1];
}

// Channel editor modals live inside a centered grid item whose height defaults
// to auto. Using `flex: 1` (flex-basis: 0%) with `min-height: 0` on nested flex
// columns collapses the scrollable body to padding-only height in WKWebView.
const cardRule = ruleBody(
  dialogCss,
  '.ol-dialog-overlay > .ol-dialog-card.ol-structured-dialog--channel',
);
assert.match(
  cardRule,
  /\bheight\s*:\s*min\([^;]+\)/,
  'channel dialog card must have a definite bounded height',
);

const channelRule = ruleBody(dialogCss, '.ol-structured-dialog--channel .ol-channel-dialog');
assert(!/\bflex\s*:\s*1\s*;/.test(channelRule), 'channel dialog must not use flex: 1 (0% basis)');
assert.match(
  channelRule,
  /\bheight\s*:\s*100%/,
  'channel dialog must fill the bounded dialog card',
);

const flowBodyRule = ruleBody(dialogCss, '.ol-dialog-flow > .ol-dialog-body');
assert(
  !/\bflex\s*:\s*1\s*;/.test(flowBodyRule),
  'dialog flow body must not use flex: 1 (0% basis)',
);

const channelBodyRule = ruleBody(globalCss, '.ol-channel-dialog-body');
assert(
  !/\bflex\s*:\s*1\s*;/.test(channelBodyRule),
  'channel dialog body must not use flex: 1 (0% basis)',
);

console.log('channel-dialog-height-contract.test.mjs passed');
