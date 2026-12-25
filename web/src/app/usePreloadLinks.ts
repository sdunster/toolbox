import { useEffect, useRef, type FocusEvent, type PointerEvent } from "react";
import { useRelayEnvironment } from "react-relay";
import { useLocation } from "react-router";
import { useCurrentUser } from "../auth/useCurrentUser";
import { preloadLikelyPage } from "./preloadPage";

/** How long a link is pointed at or focused before that looks deliberate,
 * rather than the pointer (or Tab) passing over a list of them. */
const DWELL_MS = 100;

/** The link an event happened in, if following it stays in this tab's app. */
function linkOf(target: EventTarget): HTMLAnchorElement | null {
  const link =
    target instanceof Element
      ? target.closest<HTMLAnchorElement>("a[href]")
      : null;
  if (!link || link.origin !== window.location.origin) return null;
  return link.target === "" || link.target === "_self" ? link : null;
}

/**
 * Handlers for an element that contains links, which fetch what a link's page
 * needs shortly before it is followed: once it has been pointed at or focused
 * for a moment, or as soon as it is pressed.
 */
export function usePreloadLinks() {
  const environment = useRelayEnvironment();
  const user = useCurrentUser();
  const { pathname, search } = useLocation();
  const timer = useRef<number | undefined>(undefined);
  const pointedAt = useRef<HTMLAnchorElement | null>(null);

  useEffect(() => () => window.clearTimeout(timer.current), []);

  function preload(link: HTMLAnchorElement) {
    preloadLikelyPage(environment, user, link, { pathname, search });
  }
  function preloadSoon(link: HTMLAnchorElement | null) {
    window.clearTimeout(timer.current);
    if (link) timer.current = window.setTimeout(() => preload(link), DWELL_MS);
  }

  return {
    onPointerOver(e: PointerEvent) {
      const link = linkOf(e.target);
      // Also fires on moving between the parts of one link.
      if (link === pointedAt.current) return;
      pointedAt.current = link;
      preloadSoon(link);
    },
    onFocus: (e: FocusEvent) => preloadSoon(linkOf(e.target)),
    onPointerDown(e: PointerEvent) {
      const link = linkOf(e.target);
      const newTab = e.metaKey || e.ctrlKey || e.shiftKey || e.altKey;
      if (!link || e.button !== 0 || newTab) return;
      window.clearTimeout(timer.current);
      preload(link);
    },
    // From here the page itself asks, so a late guess would only ask twice.
    onClickCapture: () => window.clearTimeout(timer.current),
  };
}
