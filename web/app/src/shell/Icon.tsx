import { GEMINI_GRADIENT, ICONS, type IconName, LOGOS, type LogoName } from "./icons";

export function Icon(props: { name: IconName; class?: string }) {
  return (
    <svg
      class={props.class ? `i ${props.class}` : "i"}
      viewBox="0 0 24 24"
      aria-hidden="true"
      innerHTML={ICONS[props.name]}
    />
  );
}

/** Provider logo: brand color, except OpenAI, GitHub and Anthropic which follow the text color. */
export function Logo(props: { name: LogoName; class?: string }) {
  const [path, fill] = LOGOS[props.name];
  return (
    <svg
      class={props.class ? `i logo ${props.class}` : "i logo"}
      viewBox="0 0 24 24"
      aria-hidden="true"
      innerHTML={`${props.name === "gemini" ? GEMINI_GRADIENT : ""}<path d="${path}" fill="${fill}" stroke="none"/>`}
    />
  );
}

const LOGO_BY_PROVIDER: Record<string, LogoName> = {
  anthropic: "claude",
  openai: "openai",
  google: "gemini",
};

export function ProviderLogo(props: { provider: string }) {
  const name = LOGO_BY_PROVIDER[props.provider.toLowerCase()];
  return name ? <Logo name={name} /> : <Icon name="user" />;
}
