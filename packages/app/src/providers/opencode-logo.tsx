export function OpenCodeLogo(props: { class?: string }) {
  return (
    <svg
      data-component="nexus-logo"
      aria-hidden="true"
      class={props.class}
      viewBox="0 0 16 16"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
    >
      <path d="M8 0L15.2 4V12L8 16L0.8 12V4L8 0Z" fill="currentColor" opacity="0.22" />
      <path d="M8 2.1L13.3 5.05V10.95L8 13.9L2.7 10.95V5.05L8 2.1Z" stroke="currentColor" stroke-width="1.2" />
      <path d="M8 5.1L10.6 6.55V9.45L8 10.9L5.4 9.45V6.55L8 5.1Z" fill="currentColor" />
    </svg>
  )
}
