/**
 * Custom shadcn/ui-inspired component layer (zero native ugly form controls).
 * Upgrades <select> into glass popover Selects, <input type="range"> into filled
 * shadcn Sliders, and syncs dynamically when options change (e.g. camera list).
 */

const CHEVRON_SVG = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>`;
const CHECK_SVG = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>`;

let activeDropdown: { menu: HTMLDivElement; trigger: HTMLButtonElement } | null = null;

function closeActiveDropdown() {
  if (!activeDropdown) return;
  activeDropdown.menu.classList.add("hidden");
  activeDropdown.trigger.setAttribute("aria-expanded", "false");
  activeDropdown = null;
}

export function refreshShadcnSelect(select: HTMLSelectElement) {
  const trigger = select.parentElement?.querySelector<HTMLButtonElement>(".sh-select-trigger");
  const menu = select.parentElement?.querySelector<HTMLDivElement>(".sh-select-menu");
  if (!trigger || !menu) return;

  const selectedOpt = select.options[select.selectedIndex];
  const labelSpan = trigger.querySelector<HTMLSpanElement>(".sh-select-label");
  if (labelSpan) {
    labelSpan.textContent = selectedOpt ? selectedOpt.textContent : "Select...";
  }

  menu.innerHTML = "";
  Array.from(select.options).forEach((opt) => {
    const item = document.createElement("button");
    item.type = "button";
    item.className = "sh-select-item" + (opt.value === select.value ? " selected" : "");
    item.innerHTML = `<span class="sh-select-item-text"></span><span class="sh-select-check">${opt.value === select.value ? CHECK_SVG : ""}</span>`;
    (item.querySelector(".sh-select-item-text") as HTMLSpanElement).textContent = opt.textContent ?? "";
    item.addEventListener("click", (e) => {
      e.stopPropagation();
      if (select.value !== opt.value) {
        select.value = opt.value;
        select.dispatchEvent(new Event("change", { bubbles: true }));
        select.dispatchEvent(new Event("input", { bubbles: true }));
      }
      refreshShadcnSelect(select);
      closeActiveDropdown();
    });
    menu.appendChild(item);
  });
}

function upgradeSelect(select: HTMLSelectElement) {
  if (select.dataset.shUpgraded === "1") {
    refreshShadcnSelect(select);
    return;
  }
  select.dataset.shUpgraded = "1";

  const wrapper = document.createElement("div");
  wrapper.className = "sh-select-wrap";
  select.parentNode?.insertBefore(wrapper, select);
  wrapper.appendChild(select);
  select.classList.add("sh-native-hidden");

  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = "sh-select-trigger";
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  trigger.innerHTML = `<span class="sh-select-label"></span><span class="sh-select-chevron">${CHEVRON_SVG}</span>`;

  const menu = document.createElement("div");
  menu.className = "sh-select-menu hidden";
  menu.setAttribute("role", "listbox");

  wrapper.append(trigger, menu);

  trigger.addEventListener("click", (e) => {
    e.stopPropagation();
    const isOpen = !menu.classList.contains("hidden");
    closeActiveDropdown();
    if (!isOpen) {
      refreshShadcnSelect(select);
      menu.classList.remove("hidden");
      trigger.setAttribute("aria-expanded", "true");
      // Flip menu upward if near bottom of viewport
      const rect = trigger.getBoundingClientRect();
      const spaceBelow = window.innerHeight - rect.bottom;
      if (spaceBelow < 200 && rect.top > spaceBelow) {
        menu.classList.add("flip-up");
      } else {
        menu.classList.remove("flip-up");
      }
      activeDropdown = { menu, trigger };
    }
  });

  select.addEventListener("change", () => refreshShadcnSelect(select));
  refreshShadcnSelect(select);
}

function updateRangeFill(input: HTMLInputElement) {
  const min = Number(input.min || 0);
  const max = Number(input.max || 100);
  const val = Number(input.value || 0);
  const pct = max > min ? ((val - min) / (max - min)) * 100 : 0;
  input.style.setProperty("--sh-range-pct", `${pct}%`);
}

export function initShadcnUi() {
  document.querySelectorAll<HTMLSelectElement>("select").forEach(upgradeSelect);

  document.querySelectorAll<HTMLInputElement>('input[type="range"]').forEach((range) => {
    range.classList.add("sh-slider");
    updateRangeFill(range);
    range.addEventListener("input", () => updateRangeFill(range));
    range.addEventListener("change", () => updateRangeFill(range));
  });

  document.addEventListener("click", closeActiveDropdown);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeActiveDropdown();
  });
}
