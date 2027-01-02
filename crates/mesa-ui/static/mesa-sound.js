/*
 * The sounds of a project: each with its shape and its length. A tap plays it, another one stops.
 */
(function sound() {
  'use strict';

  var BARS = 36;
  // A long song is not unpacked only to draw its shape.
  var MOST_BYTES = 3 * 1024 * 1024;
  var PLAY = 'M8 5.5v13l11-6.5z';
  var STOP = 'M7 7h10v10H7z';

  var player = new Audio();
  var playing = null;

  function told(seconds) {
    if (!isFinite(seconds)) { return ''; }
    if (seconds < 10) { return seconds.toFixed(1) + ' s'; }
    var whole = Math.round(seconds);
    return Math.floor(whole / 60) + ':' + String(whole % 60).padStart(2, '0');
  }

  /* How loud each part is, from 0 to 1. */
  function shape(samples) {
    var part = Math.max(1, Math.floor(samples.length / BARS));
    var step = Math.max(1, Math.floor(part / 400));
    var bars = [];
    for (var bar = 0; bar < BARS; bar += 1) {
      var most = 0;
      for (var at = bar * part; at < Math.min(samples.length, (bar + 1) * part); at += step) {
        most = Math.max(most, Math.abs(samples[at]));
      }
      bars.push(most);
    }
    var loudest = Math.max.apply(null, bars) || 1;
    return bars.map(function (one) { return one / loudest; });
  }

  function read(file) {
    if (file.size <= MOST_BYTES) {
      return fetch(file.url).then(function (answer) { return answer.arrayBuffer(); })
        .then(function (bytes) { return new OfflineAudioContext(1, 1, 22050).decodeAudioData(bytes); })
        .then(function (audio) { return { bars: shape(audio.getChannelData(0)), seconds: audio.duration }; });
    }
    return new Promise(function (done, failed) {
      var probe = new Audio();
      probe.preload = 'metadata';
      probe.onloadedmetadata = function () {
        done({ bars: new Array(BARS).fill(0.3), seconds: probe.duration });
      };
      probe.onerror = failed;
      probe.src = file.url;
    });
  }

  function icon(card, path) { card.querySelector('.sound-play path').setAttribute('d', path); }

  /* Fill a row that has only its name. */
  function show(card, file) {
    if (card.dataset.sound === file.url) { return; }
    card.dataset.sound = file.url;
    card.classList.add('there');
    if (!card.querySelector('.sound-play')) {
      var button = document.createElement('span');
      button.className = 'sound-play';
      button.innerHTML = '<svg width="20" height="20" viewBox="0 0 24 24" fill="currentColor"><path/></svg>';
      card.prepend(button);
      icon(card, PLAY);
    }
    // Chat buttons keep a stable size and need no second decode for a waveform.
    if (card.classList.contains('file-link')) { return; }
    if (!card.querySelector('.sound-shape')) {
      card.append(document.createElement('span'), document.createElement('small'));
      card.children[2].className = 'sound-shape';
    }
    read(file).then(function (about) {
      card.querySelector('.sound-shape').replaceChildren.apply(
        card.querySelector('.sound-shape'),
        about.bars.map(function (loud) {
          var bar = document.createElement('i');
          bar.style.height = Math.round(10 + loud * 90) + '%';
          return bar;
        })
      );
      card.querySelector('small').textContent = told(about.seconds);
    }).catch(function (error) { console.warn('sound:', error); });
  }

  function mark(share) {
    if (!playing || playing.classList.contains('file-link')) { return; }
    playing.querySelectorAll('.sound-shape i').forEach(function (bar, at) {
      bar.classList.toggle('on', at < share * BARS);
    });
  }

  function stop() {
    if (!playing) { return; }
    player.pause();
    mark(0);
    playing.classList.remove('playing');
    playing.setAttribute('aria-pressed', 'false');
    icon(playing, PLAY);
    playing = null;
  }

  function follow() {
    if (!playing) { return; }
    // It ends with the page on which it stands.
    if (player.ended || !playing.isConnected) { stop(); return; }
    mark(player.duration ? player.currentTime / player.duration : 0);
    window.requestAnimationFrame(follow);
  }

  function toggle(card, path) {
    var again = card === playing;
    stop();
    if (again || !card.dataset.sound) { return; }
    playing = card;
    card.classList.add('playing');
    card.setAttribute('aria-pressed', 'true');
    icon(card, STOP);
    player.src = card.dataset.sound;
    player.play().then(follow).catch(function (error) {
      // Another one was tapped meanwhile.
      if (error.name === 'AbortError' || playing !== card) { return; }
      console.warn('sound:', error);
      stop();
      if (!card.isConnected) { return; }
      // Not every kind of sound can be played here. Another app may know it.
      if (window.onMesaMade) { window.onMesaMade('open', path, 'sound'); }
    });
  }

  window.mesaSound = { show: show, toggle: toggle };
})();
