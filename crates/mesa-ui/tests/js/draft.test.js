'use strict';

const test = require('node:test');
const { inChrome } = require('./page.js');

const page = {
  body: '<div class="draft-stage" id="draft-stage" style="top:0;right:0;bottom:auto;width:200px;height:400px"></div>',
  scripts: ['mesa-live.js', 'mesa-draft.js'],
  before: 'window.told = []; window.onMesaDraft = (...what) => window.told.push(what);'
};

test('A drawing keeps what stays, and tells what is touched and seen', async () => {
  await inChrome(page, async function () {
    const styles = 'html:not(.painted) .tab{display:none}.tab{height:60px}.list{height:300px;overflow:auto}.list p{height:200px;margin:0}';
    const draw = (tab, more) => `<nav data-src="a.rs:1"><button class="tab" data-on-click="4" data-src="a.rs:2">
      <span data-on-click="7" data-src="a.rs:3">${tab}</span></button>
      <input class="field" data-on-input="9" data-src="a.rs:4" value=""></nav>${more}
      <div class="list" data-src="a.rs:9"><p data-src="a.rs:10">One</p><p data-src="a.rs:10">Two</p></div>`;
    const scripts = ['document.documentElement.className += " painted"; var my = { sun: (n) => "<b class=sun data-src=\'a.rs:8\' style=\'height:" + n + "px\'>&</b>", grow: () => { my.sun = () => "<i class=grown data-src=\'a.rs:7\'>x</i>"; } }', 'nothing.here()'];
    const sun = '<div>\uE000my.sun [9]\uE001 \uE002my.sun [&quot;\\uE002my.moon []\\uE0011&quot;]\uE001 \uE000my.moon []\uE001</div>';
    mesaDraft.show('draft-stage', draw('Home', sun), [], styles, scripts);
    const frame = await until(() => document.querySelector('.draft-stage iframe.runs'), 'the frame');
    check(frame.style.width === innerWidth + 'px', 'The app is not as wide as the phone: ' + frame.style.width);
    check(/^scale\(0\.\d+\)$/.test(frame.style.transform), frame.style.transform);
    check(frame.getAttribute('sandbox') === 'allow-scripts allow-forms', 'The frame is not locked');

    const seen = await until(() => told.find((what) => what[0] === 'see'), 'what is seen');
    check(seen[1].split('\n').includes('a.rs:2'), JSON.stringify(seen));
    check(seen[1].split('\n').includes('a.rs:8'), 'The script did not draw: ' + JSON.stringify(seen));

    // Something new above the list: the list itself stays the same.
    told.length = 0;
    mesaDraft.show('draft-stage', draw('Start', '<div class="menu" data-src="a.rs:6">Menu</div>' + sun), ['my.grow []'], '');
    const next = await until(() => told.find((what) => what[0] === 'see'), 'what is seen then');
    check(next[1].split('\n').includes('a.rs:6'), JSON.stringify(next));
    check(next[1].split('\n').includes('a.rs:7'), 'The script was not called: ' + JSON.stringify(next));
    check(document.querySelector('.draft-stage iframe') === frame, 'The frame was made anew');

    mesaDraft.stop();
    check(!document.querySelector('.draft-stage iframe'), 'The frame stays');
  });
});
