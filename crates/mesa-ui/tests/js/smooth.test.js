'use strict';

// What keeps pictures and the chat smooth on a phone, in a real page.
const test = require('node:test');
const { inChrome } = require('./page.js');

test('A picture is a finished layer only while it moves, and what it covers is not drawn', () => inChrome({
  scripts: ['mesa-motion.js'],
  body: `<main class="app"><div class="stage" id="behind"><p>Chat</p></div>
    <section id="view" class="picture-view"><div class="picture"></div>
    <button class="picture-btn away"></button></section></main>`
}, async function () {
  const view = document.getElementById('view');
  const picture = view.querySelector('.picture');
  const wait = (ms) => new Promise((next) => setTimeout(next, ms));
  const drawn = () => document.querySelector('#behind p').checkVisibility();
  const send = (type, x, y) => view.dispatchEvent(
    new PointerEvent(type, { bubbles: true, pointerId: 1, clientX: x, clientY: y }));
  window.mesaPicture('view');
  check(drawn(), 'the chat was gone before the picture covered it');
  await until(() => !drawn(), 'the chat rests behind the picture');
  check(!picture.style.willChange, 'a resting picture must be painted sharp');

  send('pointerdown', 150, 100);
  send('pointermove', 150, 150);
  check(picture.style.willChange === 'translate, scale', 'a moving picture is painted again each time');
  check(drawn(), 'a pull down shows no chat');
  send('pointerup', 150, 150);
  check(!drawn(), 'the chat is still drawn after a short pull');
  await wait(100);
  check(picture.style.willChange, 'it was painted again while it still sprang back');
  await until(() => !picture.style.willChange, 'it is painted sharp again');

  view.remove();
  check(drawn(), 'the chat did not come back');
}));

test('The chat follows its end, and keeps its place behind another tab', () => inChrome({
  scripts: ['mesa-bridge.js'],
  body: `<div id="pane"><div id="chat-scroller" style="height:300px;overflow:auto;overflow-anchor:none">
    <div id="rows" style="height:3000px"></div></div><button class="scroll-pill"></button></div>`
}, async function () {
  const pane = document.getElementById('pane');
  const chat = document.getElementById('chat-scroller');
  const rows = document.getElementById('rows');
  const pill = document.querySelector('.scroll-pill');
  const frames = async () => {
    for (let i = 0; i < 3; i += 1) await new Promise((next) => requestAnimationFrame(next));
  };
  const drew = async () => { window.mesaBridge.chatAfterRender('chat-scroller'); await frames(); };
  const ends = () => chat.scrollHeight - chat.scrollTop - chat.clientHeight < 2;
  await drew();
  check(ends(), 'it does not start at its end');
  rows.style.height = '3400px';
  await drew();
  check(ends(), 'it does not follow a new message');

  // Much more is written in the moment in which it scrolls.
  rows.style.height = '3500px';
  window.mesaBridge.chatAfterRender('chat-scroller');
  await new Promise((next) => requestAnimationFrame(next));
  rows.style.height = '3700px';
  await frames();
  check(pane.dataset.scrolledUp === '0', 'a long piece of an answer was taken for a finger');
  await drew();
  check(ends(), 'it stopped following the answer');

  // Another tab, while more is written.
  pane.className = 'hidden';
  rows.style.height = '3900px';
  await drew();
  pane.className = '';
  await drew();
  check(ends(), 'it is not at its end after another tab');

  let writes = 0;
  new MutationObserver((all) => { writes += all.length; }).observe(pane, { attributes: true });
  for (let top = 1000; top > 400; top -= 100) { chat.scrollTop = top; await frames(); }
  check(pane.dataset.scrolledUp === '1' && pill.tabIndex === 0, 'no way back to the end');
  check(writes === 1, 'scrolling styled the chat ' + writes + ' times');
  pane.style.display = 'none';
  await drew();
  pane.style.display = '';
  chat.scrollTop = 500;
  await drew();
  check(chat.scrollTop === 500, 'the place that was read is gone: ' + chat.scrollTop);

  // A finger stops the way to the newest message.
  window.mesaBridge.scrollChatToBottom('chat-scroller');
  await until(() => chat.scrollTop > 2750, 'it glides to its end');
  chat.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
  await frames();
  const stopped = chat.scrollTop;
  check(!ends(), 'the finger came too late for this check');
  rows.style.height = '4300px';
  await drew();
  check(chat.scrollTop === stopped, 'it went on under the finger: ' + stopped + ' to ' + chat.scrollTop);
  check(pane.dataset.scrolledUp === '1', 'no way back after a finger stopped it');
}));

test('A new height of the dock or the keyboard does not style the chat anew', () => inChrome({
  scripts: ['mesa-bridge.js'],
  body: `<main class="app"><div class="stage"><div class="chat-pane enter-right">
    <div id="chat-scroller" class="chat-scroller"><div class="chat-column"><p>Hello</p></div></div>
    </div></div><div class="dock"></div></main>`
}, async function () {
  const value = (selector, name) => getComputedStyle(document.querySelector(selector)).getPropertyValue(name).trim();
  const tell = window.mesaBridge.tellApp;
  tell('--dock', 180);
  check(value('.chat-scroller', '--dock') === '180px', 'the chat does not end above the dock');
  check(value('.chat-column p', '--dock') === '0px', 'each message hears of the dock');
  check(document.documentElement.style.getPropertyValue('--dock') === '', 'the whole page hears of the dock');
  const before = parseFloat(getComputedStyle(document.getElementById('chat-scroller')).paddingBottom);
  window.mesaBridge.setInsets(30, 20, 300, 'end');
  const after = parseFloat(getComputedStyle(document.getElementById('chat-scroller')).paddingBottom);
  check(after - before === 218, 'the chat does not end above the keyboard: ' + (after - before));
  check(value('.dock', '--ime') === '300px', 'the dock does not ride on the keyboard');
  check(value('.chat-column p', '--ime-committed') === '0px', 'each message hears of the keyboard');
  window.mesaBridge.setInsets(30, 20, 0, 'end');
  check(parseFloat(getComputedStyle(document.getElementById('chat-scroller')).paddingBottom) === before, 'the room stayed');
}));

test('A chat behind another tab stays finished, and the page above it takes the taps', () => inChrome({
  scripts: [],
  body: `<main class="app"><div class="stage"><div class="chat-pane enter-right"><button id="old">Old</button></div>
    <div class="files-pane hidden"><button id="new">New</button></div></div></main>`
}, async function () {
  const [chat, files] = document.querySelector('.stage').children;
  const at = () => document.elementFromPoint(200, 400).closest('.stage > *');
  check(at() === chat, 'the chat takes no taps');
  chat.className = 'chat-pane leave-left';
  files.className = 'files-pane enter-right';
  check(at() === files, 'the page that goes takes the taps');
  chat.className = 'chat-pane hidden';
  check(at() === files, 'the hidden chat takes the taps');
  check(!document.getElementById('old').checkVisibility(), 'the hidden chat is seen');
  check(getComputedStyle(chat).display === 'flex', 'the chat is thrown away');
  document.getElementById('old').focus();
  check(document.activeElement.id !== 'old', 'something hidden can be chosen');
  files.className = 'files-pane leave-right';
  chat.className = 'chat-pane enter-left';
  check(at() === chat, 'the chat did not come back');
  files.className = 'files-pane hidden';
  check(getComputedStyle(files).display === 'none', 'a small page is not hidden');
}));

test('Zoom uses a bounded canvas, then restores detail for the visible part', () => inChrome({
  scripts: ['mesa-motion.js'],
  body: '<section id="view" class="picture-view"><img class="picture"><button class="away picture-btn"></button></section>'
}, async () => {
  const view = document.getElementById('view');
  const original = document.createElement('canvas');
  original.width = 2400;
  original.height = 1200;
  original.getContext('2d').fillRect(0, 0, 2400, 1200);
  view.querySelector('img').src = original.toDataURL();
  mesaPicture('view');
  const layer = await until(() => view.querySelector('canvas.picture'), 'photo layer');
  check(layer.width < original.width, 'full picture painted at once');
  const send = (type, id, x) => view.dispatchEvent(new PointerEvent(type,
    { bubbles: true, pointerId: id, clientX: x, clientY: 200 }));
  send('pointerdown', 1, 150);
  send('pointerdown', 2, 250);
  send('pointermove', 1, 0);
  send('pointermove', 2, 400);
  send('pointerup', 1, 0);
  send('pointerup', 2, 400);
  const detail = await until(() => view.querySelector('canvas.picture-detail'), 'sharp crop');
  check(detail.width <= view.clientWidth + 2, 'crop includes offscreen pixels');
  send('pointerdown', 3, 200);
  check(!detail.isConnected, 'old crop stayed over moving picture');
}));
