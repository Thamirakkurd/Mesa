'use strict';

const test = require('node:test');
const { inChrome } = require('./page.js');

const card = (path, more, name) =>
  `<span class="made" aria-label="${name}" data-kind="picture" data-file="${path}"${more}><span class="made-name">${name}</span></span>`;

test('A picture comes in pieces, shows once, and opens large', () => inChrome({
  scripts: ['mesa-made.js'],
  before: `
    const png = atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==');
    window.bytes = Uint8Array.from(png, (one) => one.charCodeAt(0));
    window.told = [];
    window.stamp = 5;
    // The engine: 30 bytes at once, and one file that does not exist.
    window.onMesaMade = (what, path, more) => {
      told.push([what, path, more]);
      if (what !== 'read') return;
      const [at, known] = more.split(' ').map(Number);
      const there = path !== '/no.png';
      const piece = !there || known === stamp ? new Uint8Array() : bytes.slice(at, at + 30);
      setTimeout(() => mesaMade.take(path, 'image/png', there ? bytes.length : 0, stamp, at, piece), 5);
    };`,
  body: `<div class="msg-assistant">
    <p>${card('/a.png', ' data-sure="1"', 'The map')} <a class="file-link" data-file="/a.png">a.png</a></p>
    ${card('/a.png', '', 'a.png')} ${card('/no.png', '', 'no.png')} ${card('/no.png', ' data-sure="1"', 'Lost')}
    <a class="file-link" data-file="src/main.rs">main.rs</a> <a href="http://localhost:8080/x">Server</a></div>`,
}, async () => {
  const picture = await until(() => document.querySelector('.made.there img'), 'the picture');
  await until(() => picture.naturalWidth === 1, 'its bytes are right');
  check(picture.alt === 'The map' && picture.src.startsWith('blob:'), picture.outerHTML);
  check(told.filter((one) => one[1] === '/a.png').length === Math.ceil(bytes.length / 30), JSON.stringify(told));
  await until(() => document.querySelectorAll('.made').length === 2, 'the second one goes');

  told.length = 0;
  document.querySelector('.file-link').click();
  await until(() => told.some((one) => one[0] === 'large' && one[1] === '/a.png' && one[2] === 'picture'), 'it is large');
  check(mesaMade.url('/a.png') === picture.src, 'The large one is another file');
  document.querySelector('[data-file="src/main.rs"]').click();
  document.querySelector('a[href]').click();
  check(told.some((one) => one.join() === 'open,src/main.rs,'), JSON.stringify(told));
  check(told.some((one) => one.join() === 'server,http://localhost:8080/x,'), JSON.stringify(told));

  // The answer is written again: the picture is there at once, and nothing is read again.
  told.length = 0;
  const answer = document.querySelector('.msg-assistant');
  answer.innerHTML = answer.innerHTML.replace(/<img[^>]*>/, '');
  await until(() => document.querySelector('.made.there img'), 'the picture again');
  check(!told.some((one) => one[1] === '/a.png'), JSON.stringify(told));

  // What is not there keeps its name where the answer shows it.
  const lost = await until(() => document.querySelector('.made.gone'), 'the lost one');
  check(lost.textContent.trim() === 'Lost', lost.outerHTML);
}));

test('A sent video loads once on tap, even without an extension', () => inChrome({
  scripts: ['mesa-made.js'],
  before: 'window.told = []; window.onMesaMade = (...args) => told.push(args);',
  body: '<div class="sent-video" data-file="sent:chat/id/clip"><span>clip</span></div>'
}, async () => {
  const card = document.querySelector('.sent-video');
  check(!told.length, 'video loaded before tap');
  card.firstChild.click();
  card.click();
  check(told.length === 1 && told[0].join() === 'read,sent:chat/id/clip,0 0', JSON.stringify(told));
  mesaMade.take(card.dataset.file, 'video/mp4', 1, 1, 0, new Uint8Array([1]));
  check(told[1].join() === 'large,sent:chat/id/clip,video', JSON.stringify(told));
  check(!card.classList.contains('comes') && mesaMade.url(card.dataset.file), 'video still loading');
}));

test('A tap before a sound arrives plays it, and a second tap stops it', () => inChrome({
  scripts: ['mesa-sound.js', 'mesa-made.js'],
  before: `
    window.told = [];
    window.onMesaMade = (...args) => told.push(args);
    HTMLMediaElement.prototype.play = function () {
      window.started = this.src;
      return Promise.resolve();
    };`,
  body: '<div class="asset"><span class="made" data-kind="sound" data-file="test.wav" data-sure="1"><span class="made-name">test</span></span></div>'
}, async () => {
  const card = document.querySelector('.made');
  card.firstChild.click();
  check(told[0].join() === 'read,test.wav,0 0', JSON.stringify(told));
  mesaMade.take('test.wav', 'audio/wav', 1, 1, 0, new Uint8Array([0]));
  check(window.started && started === mesaMade.url('test.wav'), 'tap lost during load');
  check(card.classList.contains('playing'), 'no stop button');
  card.querySelector('.sound-play').click();
  check(!card.classList.contains('playing'), 'still playing');
}));
