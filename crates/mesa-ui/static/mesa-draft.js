/*
 * Draft UI: the app of a project, as the daemon draws it from its code.
 *
 * The drawing stands in a locked frame of `mesa-live.js`. Everything that does something has a
 * number (`data-on-click="12"`). A touch sends the numbers to the daemon, which runs that part
 * of the app and sends the page as it is afterwards.
 */
(function draft() {
  'use strict';

  /* ---- inside the frame ------------------------------------------------- */

  // This function is not called here. Its text is the second script of the frame.
  function inside() {
    var EVENTS = {
      click: 'click', input: 'input', change: 'change', submit: 'submit', keydown: 'keydown',
      keyup: 'keyup', pointerdown: 'pointerdown', pointerup: 'pointerup', pointercancel: 'pointercancel',
      contextmenu: 'contextmenu', focusin: 'focus', focusout: 'blur'
    };
    // Dioxus draws into the element with this name. What scripts add stands beside it.
    var main = document.createElement('div');
    main.id = 'main';
    var typed = 0;
    var looking = 0;
    var seen = '';
    var worn = '';

    function post(message) {
      message.live = 'more';
      window.parent.postMessage(message, '*');
    }

    // The same thing in two drawings: the same tag from the same line of the code.
    function key(node) {
      return node.nodeType === 1 ? node.nodeName + ' ' + (node.getAttribute('data-src') || '') : '#' + node.nodeType;
    }
    // Change `now` into `next` and keep what is there already. So movements go on, lists stay
    // where they were scrolled to, and only what is new appears.
    function morph(now, next) {
      var old = now.firstChild;
      while (next.firstChild) {
        var wanted = next.firstChild;
        var same = old;
        while (same && key(same) !== key(wanted)) { same = same.nextSibling; }
        if (!same) {
          now.insertBefore(wanted, old);
          continue;
        }
        while (old !== same) {
          var gone = old;
          old = old.nextSibling;
          gone.remove();
        }
        old = old.nextSibling;
        wanted.remove();
        if (same.nodeType === 1) { update(same, wanted); } else if (same.nodeValue !== wanted.nodeValue) {
          same.nodeValue = wanted.nodeValue;
        }
      }
      while (old) {
        var rest = old;
        old = old.nextSibling;
        rest.remove();
      }
    }
    function update(here, wanted) {
      Array.from(here.attributes).forEach(function (one) {
        if (!wanted.hasAttribute(one.name)) { here.removeAttribute(one.name); }
      });
      Array.from(wanted.attributes).forEach(function (one) {
        if (here.getAttribute(one.name) !== one.value) { here.setAttribute(one.name, one.value); }
      });
      if (here.nodeName === 'INPUT' && (here.type === 'checkbox' || here.type === 'radio')) {
        here.checked = wanted.hasAttribute('checked');
      } else if (/^(INPUT|TEXTAREA|SELECT)$/.test(here.nodeName)) {
        // Who is typing is ahead of the drawing.
        var value = wanted.getAttribute('value');
        var busy = document.activeElement === here && Date.now() - typed < 400;
        if (value !== null && here.value !== value && !busy) { here.value = value; }
      }
      morph(here, wanted);
    }

    // `myMap.show ["here"]`: call a function of the app's own scripts.
    function call(words) {
      var at = words.indexOf(' ');
      try {
        var on = window;
        var does = words.slice(0, at).split('.').reduce(function (from, name) {
          on = from;
          return from[name];
        }, window);
        var given = JSON.parse(words.slice(at + 1)).map(function (one) {
          return typeof one === 'string' ? answered(one.replace(/\uE002/g, '\uE000')) : one;
        });
        var said = does.apply(on, given);
        return said === undefined || said === null ? '' : String(said);
      } catch (ignored) {
        return '';
      }
    }
    // The page holds such calls where their answers belong: markup from E000 to E001, words
    // from E002 to E001. What such a call is given can hold other calls.
    var helper = document.createElement('textarea');
    function answered(page) {
      var all = '';
      for (var at = 0; at < page.length;) {
        var from = page.slice(at).search(/[\uE000\uE002]/);
        if (from < 0) { return all + page.slice(at); }
        from += at;
        all += page.slice(at, from);
        at = from + 1;
        for (var deep = 1; deep > 0 && at < page.length; at += 1) {
          deep += page[at] === '\uE001' ? -1 : /[\uE000\uE002]/.test(page[at]) ? 1 : 0;
        }
        var words = page.slice(from + 1, at - 1);
        if (page[from] === '\uE000') {
          all += call(words);
        } else {
          helper.innerHTML = words;
          all += call(helper.value).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
        }
      }
      return all;
    }

    function show(page) {
      page = answered(page);
      var parsed = new DOMParser().parseFromString('<body>' + page + '</body>', 'text/html');
      parsed.querySelectorAll('script').forEach(function (one) { one.remove(); });
      morph(main, parsed.body);
      document.querySelectorAll('textarea[value]').forEach(function (one) {
        if (!one.dataset.filled) { one.dataset.filled = '1'; one.value = one.getAttribute('value'); }
      });
      lookLater();
    }

    // Mostly there is only more than before, such as a new picture. What is there stays as it is:
    // a font that is read again would be gone for a moment.
    function wear(styles) {
      if (styles === worn) { return; }
      var rest = styles;
      if (worn && styles.indexOf(worn) === 0) {
        rest = styles.slice(worn.length);
      } else {
        document.querySelectorAll('style.worn').forEach(function (one) { one.remove(); });
      }
      var more = document.createElement('style');
      more.className = 'worn';
      more.textContent = rest;
      document.head.appendChild(more);
      worn = styles;
    }

    function dress(root) {
      if (!root) { return; }
      var page = document.documentElement;
      page.classList.add(root.brightness);
      Object.assign(page.dataset, root.data);
      Object.keys(root.style).forEach(function (name) {
        page.style.setProperty(name, root.style[name]);
      });
    }

    // In a closed frame the browser's own store is locked. This one forgets.
    ['localStorage', 'sessionStorage'].forEach(function (name) {
      var held = new Map();
      var store = {
        getItem: function (key) { return held.has(String(key)) ? held.get(String(key)) : null; },
        setItem: function (key, value) { held.set(String(key), String(value)); },
        removeItem: function (key) { held.delete(String(key)); },
        clear: function () { held.clear(); }
      };
      Object.defineProperty(window, name, { value: store, configurable: true });
    });

    // The app's own scripts, such as one that paints the background. What they need from the
    // real app is not here, so some of them end with an error.
    function run(scripts) {
      scripts.forEach(function (text) {
        var script = document.createElement('script');
        script.textContent = text;
        document.head.appendChild(script);
      });
    }

    // What can be seen now: the lines of the code that draw it.
    function lookLater() {
      if (!looking) { looking = window.setTimeout(look, 260); }
    }
    function look() {
      looking = 0;
      var places = [];
      document.querySelectorAll('[data-src]').forEach(function (one) {
        if (places.length > 600) { return; }
        var box = one.getBoundingClientRect();
        var x = box.left + box.width / 2;
        var y = box.top + Math.min(box.height / 2, window.innerHeight - 1);
        if (!box.width || !box.height || x < 0 || y < 0 || x >= window.innerWidth || y >= window.innerHeight) { return; }
        var top = document.elementFromPoint(x, y);
        if (!top || !(one.contains(top) || top.contains(one))) { return; }
        places.push(one.getAttribute('data-src'));
      });
      places = Array.from(new Set(places));
      if (places.join() !== seen) {
        seen = places.join();
        post({ seen: places });
      }
    }

    Object.keys(EVENTS).forEach(function (type) {
      var name = 'data-on-' + EVENTS[type];
      document.addEventListener(type, function (event) {
        var numbers = [];
        for (var at = event.target; at && at.getAttribute; at = at.parentNode) {
          if (at.hasAttribute(name)) { numbers.push(at.getAttribute(name)); }
        }
        if (type === 'submit' || (type === 'click' && event.target.closest('a'))) { event.preventDefault(); }
        if (type === 'contextmenu') { event.preventDefault(); }
        if (!numbers.length) { return; }
        var target = event.target;
        var value = '';
        if (type.indexOf('key') === 0) {
          value = event.key;
        } else if (target.type === 'checkbox' || target.type === 'radio') {
          value = String(target.checked);
        } else if (typeof target.value === 'string') {
          value = target.value;
          typed = Date.now();
        }
        post({ touch: numbers.join(','), value: value });
      }, true);
    });
    document.addEventListener('scroll', lookLater, { capture: true, passive: true });

    window.addEventListener('message', function (event) {
      if (event.source !== window.parent) { return; }
      var message = event.data || {};
      if (!main.parentNode) { document.body.appendChild(main); }
      if (typeof message.styles === 'string') { wear(message.styles); }
      dress(message.root);
      if (message.scripts) {
        run(message.scripts);
        // A script may have chosen other colours.
        dress(message.root);
      }
      (message.calls || []).forEach(call);
      if (typeof message.page === 'string') {
        show(message.page);
        window.requestAnimationFrame(function () { post({ shown: true }); });
      }
    });
  }

  /* ---- Mesa's side ------------------------------------------------------ */

  var room = null;
  var last = { styles: '', scripts: [], calls: [], page: '' };

  // An app that knows light and dark mostly asks the page for it. Mesa's answer is a good one.
  function root() {
    var from = document.documentElement;
    var style = {};
    // The colour of the wallpaper. Only Mesa itself has a use for it.
    ['--h', '--c'].forEach(function (name) {
      var value = from.style.getPropertyValue(name);
      if (value) { style[name] = value; }
    });
    return {
      brightness: from.dataset.theme === 'light' ? 'light' : 'dark',
      data: Object.assign({}, from.dataset),
      style: style
    };
  }

  // The app is as wide as on the phone, only smaller, so that every line breaks where it does.
  function fit() {
    if (!room || !room.frame) { return; }
    var scale = room.host.clientWidth / window.innerWidth;
    room.frame.style.width = window.innerWidth + 'px';
    room.frame.style.height = room.host.clientHeight / scale + 'px';
    room.frame.style.transform = 'scale(' + scale + ')';
  }
  var sizes = new ResizeObserver(fit);

  function open(host) {
    room = new window.mesaLive.Room(host, null, function () { return false; }, {
      title: 'The app of this project',
      base: 'html{background:Canvas}body{margin:0}*{-webkit-tap-highlight-color:transparent}',
      more: inside,
      plain: true,
      ready: function () {
        room.say({
          root: root(), styles: last.styles, scripts: last.scripts, calls: last.calls, page: last.page
        });
        last.calls = [];
      },
      runs: function () {},
      fault: function () {},
      hears: function (message) {
        if (message.shown) { room.frame.classList.add('runs'); }
        if (!window.onMesaDraft) { return; }
        if (message.seen) {
          window.onMesaDraft('see', message.seen.join('\n'), '');
        } else if (message.touch) {
          window.onMesaDraft('touch', String(message.touch), String(message.value || ''));
        }
      }
    });
    room.open();
    fit();
    sizes.observe(host);
  }

  // Without `styles` and `scripts`, those from before still hold.
  function show(id, page, calls, styles, scripts) {
    var host = document.getElementById(id);
    if (!host) { return; }
    var rerun = !!scripts && scripts.join() !== last.scripts.join();
    if (styles) { last.styles = styles; }
    if (rerun) { last.scripts = scripts; }
    last.page = page;
    last.calls = last.calls.concat(calls);
    if (!room || room.host !== host || rerun) {
      stop();
      open(host);
      return;
    }
    if (room.ready) {
      room.say({ styles: styles || null, calls: last.calls, page: page });
      last.calls = [];
    }
  }

  function stop() {
    if (!room) { return; }
    sizes.disconnect();
    room.close();
    room = null;
  }

  window.mesaDraft = {
    show: show,
    stop: stop,
    isDark: function () { return document.documentElement.dataset.theme !== 'light'; }
  };
}());
