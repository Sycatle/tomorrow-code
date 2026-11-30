import { createSignal, type JSX, onCleanup, onMount, Show } from "solid-js";

/**
 * Renders its children only once it nears the viewport, then keeps them. Until then a placeholder of the expected
 * height holds the place, so nothing below the fold is built, laid out or painted before it is needed.
 */
export function Lazy(props: { height: number; margin?: number; children: JSX.Element }) {
  const [shown, setShown] = createSignal(false);
  let holder: HTMLDivElement | undefined;
  onMount(() => {
    if (!holder || typeof IntersectionObserver === "undefined") return setShown(true);
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          setShown(true);
          io.disconnect();
        }
      },
      { rootMargin: `${props.margin ?? 400}px 0px` },
    );
    io.observe(holder);
    onCleanup(() => io.disconnect());
  });
  return (
    <Show
      when={shown()}
      fallback={
        <div class="lazy-ph" ref={holder} style={{ "--h": `${props.height}px` }} aria-hidden="true" />
      }
    >
      {props.children}
    </Show>
  );
}
