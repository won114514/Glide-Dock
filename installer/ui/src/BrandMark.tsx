export function BrandMark({ size = 24, className }: { size?: number; className?: string }) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      width={size}
      height={size}
      viewBox="0 0 128 128"
      aria-hidden="true"
      className={className}
    >
      <path
        fill="currentColor"
        transform="translate(6.7264 0) skewX(-6)"
        d="m108 35-15 13C86 38 78 34 65 34h-5c-17 0-26 10-26 27v6c0 17 9 27 26 27h8c14 0 23-7 26-19H59l11-19h44v11c0 29-18 47-47 47h-6c-29 0-47-18-47-47v-6c0-29 18-47 47-47h4c21 0 35 8 43 21Z"
      />
    </svg>
  );
}
