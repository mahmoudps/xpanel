(async function () {
  var link = /^#(ar|en)\.([\w-]{43})$/.exec(location.hash), reason = "";
  // Shows the reader's language, and takes the secret out of the address bar and the history.
  location.replace("#" + (link ? link[1] : document.documentElement.lang));
  if (link) {
    try {
      var answer = await fetch(location.pathname, {
        method: "POST",
        headers: { "Content-Type": "application/json", "Accept-Language": link[1] },
        body: JSON.stringify({ secret: link[2] })
      });
      var said = await answer.json();
      if (answer.ok) return location.replace(said.to);
      reason = said.message || "";
    } catch (e) { /* the page says it below */ }
  }
  document.querySelectorAll("article").forEach(function (article) {
    var failed = article.querySelector(".failed");
    article.querySelector("h1").textContent = failed.dataset.title;
    article.querySelector("p").hidden = true;
    if (reason && article.lang === (link ? link[1] : "")) failed.querySelector("p").textContent = reason;
    failed.hidden = false;
  });
})();
