import { working } from "../data";
import { href } from "../router";

/** Logo "Horizon": a t whose bar is the horizon, a sun that rises (teal) while an agent works. */
export function Mark() {
  return (
    <a class="logo" classList={{ busy: working() > 0 }} href={href("/")} title="tmrw">
      <svg class="sym" viewBox="0 0 32 32" aria-hidden="true">
        <path
          d="M13 5v17a4 4 0 0 0 4 4h4"
          fill="none"
          stroke="currentColor"
          stroke-width="3.4"
          stroke-linecap="round"
        />
        <path d="M5 13h22" stroke="currentColor" stroke-width="3.4" stroke-linecap="round" />
        <path class="sun" d="M20 13a4.5 4.5 0 0 1 9 0z" />
      </svg>
      <span class="word">
        <span class="txt">tmrw</span>
        <svg class="hz" viewBox="0 0 40 14" aria-hidden="true">
          <path d="M1 11h38" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
          <path class="sun" d="M13 11a7 7 0 0 1 14 0z" />
        </svg>
      </span>
    </a>
  );
}
