(async function () {
  // SHA-256 of a short ASCII text, its first 32 bits. crypto.subtle is missing on plain http.
  var K = [], H = [], n, i, count = 0;
  for (n = 2; count < 64; n++) {
    var prime = true;
    for (i = 2; i * i <= n; i++) if (n % i === 0) { prime = false; break; }
    if (!prime) continue;
    if (count < 8) H[count] = (Math.pow(n, 0.5) * 4294967296) | 0;
    K[count++] = (Math.pow(n, 1 / 3) * 4294967296) | 0;
  }
  function turn(x, by) { return (x >>> by) | (x << (32 - by)); }
  function first(text) {
    var length = text.length, words = [], blocks = ((length + 8) >> 6) + 1, h = H.slice(), at, j;
    for (j = 0; j < blocks * 16; j++) words[j] = 0;
    for (j = 0; j < length; j++) words[j >> 2] |= text.charCodeAt(j) << (24 - (j % 4) * 8);
    words[length >> 2] |= 0x80 << (24 - (length % 4) * 8);
    words[blocks * 16 - 1] = length * 8;
    for (at = 0; at < words.length; at += 16) {
      var w = words.slice(at, at + 16), s = h.slice();
      for (j = 0; j < 64; j++) {
        if (j >= 16) {
          var a = w[j - 15], b = w[j - 2];
          w[j] = (w[j - 16] + (turn(a, 7) ^ turn(a, 18) ^ (a >>> 3)) + w[j - 7] + (turn(b, 17) ^ turn(b, 19) ^ (b >>> 10))) | 0;
        }
        var t1 = (s[7] + (turn(s[4], 6) ^ turn(s[4], 11) ^ turn(s[4], 25)) + ((s[4] & s[5]) ^ (~s[4] & s[6])) + K[j] + w[j]) | 0;
        var t2 = ((turn(s[0], 2) ^ turn(s[0], 13) ^ turn(s[0], 22)) + ((s[0] & s[1]) ^ (s[0] & s[2]) ^ (s[1] & s[2]))) | 0;
        s = [(t1 + t2) | 0, s[0], s[1], s[2], (s[3] + t1) | 0, s[4], s[5], s[6]];
      }
      for (j = 0; j < 8; j++) h[j] = (h[j] + s[j]) | 0;
    }
    return h[0] >>> 0;
  }
  function ask(body) {
    return fetch("/.well-known/xpanel-visitor", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  }
  try {
    var task = await (await ask({})).json(), limit = Math.pow(2, 32 - task.bits), answer = 0;
    while (first(task.challenge + "." + answer) >= limit) {
      answer++;
      if (answer % 2000 === 0) await new Promise(function (go) { setTimeout(go); });
    }
    if ((await ask({ challenge: task.challenge, answer: String(answer) })).ok) return location.reload();
  } catch (e) { /* the page tries again below */ }
  setTimeout(function () { location.reload(); }, 15000);
})();
