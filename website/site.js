// Postnova's site works without this; it only adds:
// - the screenshot tabs of the tour;
// - a Copy button on each install command;
// - the latest version and direct download links, from GitHub's API.

const tabs = document.querySelectorAll(".tabs button");
const tourImg = document.getElementById("tour-img");
tabs.forEach((tab) => {
  tab.addEventListener("click", () => {
    tabs.forEach((t) => t.setAttribute("aria-selected", String(t === tab)));
    tourImg.style.opacity = "0";
    const next = new Image();
    next.src = `/assets/${tab.dataset.shot}.png`;
    next.decode().catch(() => {}).finally(() => {
      tourImg.src = next.src;
      tourImg.alt = tab.dataset.alt;
      tourImg.style.opacity = "1";
    });
  });
});

if (navigator.clipboard) {
  document.querySelectorAll(".card pre").forEach((pre) => {
    const command = pre.textContent.trim();
    const button = document.createElement("button");
    button.type = "button";
    button.className = "copy";
    button.textContent = "Copy";
    button.setAttribute("aria-label", `Copy: ${command}`);
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(command);
        button.textContent = "Copied";
      } catch {
        button.textContent = "Failed";
      }
      setTimeout(() => (button.textContent = "Copy"), 2000);
    });
    pre.append(button);
  });
}

fetch("https://api.github.com/repos/satyakommula96/postnova/releases/latest")
  .then((r) => (r.ok ? r.json() : Promise.reject(r.status)))
  .then((release) => {
    const version = release.tag_name.replace(/^v/, "");
    document.querySelectorAll("[data-version]").forEach((el) => {
      el.textContent = `Version ${version}`;
    });
    document.querySelectorAll("[data-asset]").forEach((link) => {
      const asset = release.assets.find((a) => a.name.endsWith(link.dataset.asset));
      if (asset) link.href = asset.browser_download_url;
    });
  })
  .catch(() => {});
