import { GITHUB_PATH, ICONS, type IconName } from "./icons";

export function Icon(props: { name: IconName }) {
  return <svg class="i" viewBox="0 0 24 24" aria-hidden="true" innerHTML={ICONS[props.name]} />;
}

export function GithubMark() {
  return (
    <svg class="i gh" viewBox="0 0 24 24" aria-hidden="true">
      <path d={GITHUB_PATH} fill="currentColor" stroke="none" />
    </svg>
  );
}
