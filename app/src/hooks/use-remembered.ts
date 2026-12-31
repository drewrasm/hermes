import { useState } from "react";

/** State that is still there the next time the app opens. */
export function useRemembered(key: string, initial: boolean) {
  const [value, setValue] = useState(() => {
    const saved = localStorage.getItem(key);
    return saved === null ? initial : saved === "true";
  });
  const remember = (value: boolean) => {
    localStorage.setItem(key, String(value));
    setValue(value);
  };
  return [value, remember] as const;
}
