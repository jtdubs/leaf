/* Interactive step-through slideshow for leaf tutorial diagrams */
(function () {
  "use strict";

  const AUTO_INTERVAL_MS = 2400;

  // Format key labels like "Mod4 + Esc" or "Esc, l" into crisp <kbd> tags.
  function renderKeys(raw) {
    const frag = document.createDocumentFragment();
    if (!raw) return frag;

    const trimmed = raw.trim();
    // Mode / state headers render as a subtle pill rather than a keycap chord.
    if (/^(Passthrough|Layout Mode|Workspace \d+|Release Mod4)$/i.test(trimmed)) {
      const badge = document.createElement("span");
      badge.className = "stepper-state-pill";
      badge.textContent = trimmed;
      frag.appendChild(badge);
      return frag;
    }

    // Split sequences on ", " and chords on " + "
    const seqParts = trimmed.split(/,\s+/);
    seqParts.forEach((part, seqIdx) => {
      if (seqIdx > 0) {
        const sep = document.createElement("span");
        sep.className = "stepper-key-sep";
        sep.textContent = "then";
        frag.appendChild(sep);
      }
      const chordParts = part.split(/\s+\+\s+/);
      chordParts.forEach((key, chordIdx) => {
        if (chordIdx > 0) {
          const plus = document.createElement("span");
          plus.className = "stepper-key-plus";
          plus.textContent = "+";
          frag.appendChild(plus);
        }
        const kbd = document.createElement("kbd");
        kbd.textContent = key;
        frag.appendChild(kbd);
      });
    });

    return frag;
  }

  function resolveBaseDir(src) {
    const idx = src.lastIndexOf("/");
    return idx >= 0 ? src.slice(0, idx + 1) : "";
  }

  async function initStepper(root) {
    const src = root.getAttribute("data-src");
    const captionFallback = root.getAttribute("data-caption") || "";
    if (!src) return;

    root.setAttribute("tabindex", "0");
    root.setAttribute("role", "region");
    root.setAttribute("aria-label", captionFallback || "Interactive walkthrough");

    let manifest;
    try {
      const resp = await fetch(src);
      if (!resp.ok) throw new Error("HTTP " + resp.status);
      manifest = await resp.json();
    } catch (_err) {
      root.innerHTML = "";
      const empty = document.createElement("div");
      empty.className = "stepper-placeholder";
      empty.textContent =
        "Walkthrough frames not yet built. Run `just record-demos && just docs-serve` to preview locally.";
      root.appendChild(empty);
      return;
    }

    const steps = Array.isArray(manifest.steps) ? manifest.steps : [];
    if (steps.length === 0) return;

    const baseDir = resolveBaseDir(src);
    let current = 0;
    let timer = null;

    // Preload images for instant stepping.
    steps.forEach((s) => {
      const pre = new Image();
      pre.src = baseDir + s.image;
    });

    root.innerHTML = "";

    const stage = document.createElement("div");
    stage.className = "stepper-stage";

    const img = document.createElement("img");
    img.className = "stepper-img";
    img.decoding = "async";
    stage.appendChild(img);

    const counter = document.createElement("div");
    counter.className = "stepper-counter";
    stage.appendChild(counter);

    const info = document.createElement("div");
    info.className = "stepper-info";

    const keysEl = document.createElement("div");
    keysEl.className = "stepper-keys";

    const captionEl = document.createElement("div");
    captionEl.className = "stepper-caption";

    info.appendChild(keysEl);
    info.appendChild(captionEl);

    const controls = document.createElement("div");
    controls.className = "stepper-controls";

    const prevBtn = document.createElement("button");
    prevBtn.type = "button";
    prevBtn.className = "stepper-btn";
    prevBtn.textContent = "← Prev";
    prevBtn.setAttribute("aria-label", "Previous step");

    const dots = document.createElement("div");
    dots.className = "stepper-dots";
    const dotButtons = steps.map((s, idx) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "stepper-dot";
      btn.title = `Step ${idx + 1}: ${s.caption || ""}`;
      btn.setAttribute("aria-label", `Go to step ${idx + 1}`);
      btn.addEventListener("click", () => {
        stopAuto();
        goTo(idx);
      });
      dots.appendChild(btn);
      return btn;
    });

    const nextBtn = document.createElement("button");
    nextBtn.type = "button";
    nextBtn.className = "stepper-btn";
    nextBtn.textContent = "Next →";
    nextBtn.setAttribute("aria-label", "Next step");

    const playBtn = document.createElement("button");
    playBtn.type = "button";
    playBtn.className = "stepper-btn stepper-btn-play";
    playBtn.textContent = "▶ Auto";
    playBtn.setAttribute("aria-label", "Toggle auto-advance");

    controls.appendChild(prevBtn);
    controls.appendChild(dots);
    controls.appendChild(nextBtn);
    controls.appendChild(playBtn);

    root.appendChild(stage);
    root.appendChild(info);
    root.appendChild(controls);

    function goTo(index) {
      current = (index + steps.length) % steps.length;
      const step = steps[current];
      img.src = baseDir + step.image;
      img.alt = step.caption || `Step ${current + 1}`;
      counter.textContent = `${current + 1} / ${steps.length}`;

      keysEl.innerHTML = "";
      keysEl.appendChild(renderKeys(step.keys));
      captionEl.textContent = step.caption || "";

      dotButtons.forEach((btn, idx) => {
        btn.classList.toggle("is-active", idx === current);
        btn.setAttribute("aria-current", idx === current ? "step" : "false");
      });
    }

    function stopAuto() {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
        playBtn.textContent = "▶ Auto";
        playBtn.classList.remove("is-playing");
      }
    }

    function toggleAuto() {
      if (timer !== null) {
        stopAuto();
      } else {
        playBtn.textContent = "⏸ Pause";
        playBtn.classList.add("is-playing");
        timer = setInterval(() => goTo(current + 1), AUTO_INTERVAL_MS);
      }
    }

    prevBtn.addEventListener("click", () => {
      stopAuto();
      goTo(current - 1);
    });

    nextBtn.addEventListener("click", () => {
      stopAuto();
      goTo(current + 1);
    });

    playBtn.addEventListener("click", toggleAuto);

    stage.addEventListener("click", () => {
      stopAuto();
      goTo(current + 1);
    });

    root.addEventListener("keydown", (ev) => {
      if (ev.key === "ArrowRight") {
        ev.preventDefault();
        stopAuto();
        goTo(current + 1);
      } else if (ev.key === "ArrowLeft") {
        ev.preventDefault();
        stopAuto();
        goTo(current - 1);
      } else if (ev.key === "Home") {
        ev.preventDefault();
        stopAuto();
        goTo(0);
      } else if (ev.key === "End") {
        ev.preventDefault();
        stopAuto();
        goTo(steps.length - 1);
      } else if (ev.key === " ") {
        ev.preventDefault();
        toggleAuto();
      }
    });

    goTo(0);
  }

  document.addEventListener("DOMContentLoaded", () => {
    document.querySelectorAll(".leaf-stepper").forEach(initStepper);
  });
})();
