import { Suspense } from "react";
import { ErrorBoundary } from "react-error-boundary";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import PageErrorFallback from "../components/PageErrorFallback";
import { lazyWithReload } from "./lazyWithReload";

const Page = () => <p>The page</p>;

function show(Chunk: ReturnType<typeof lazyWithReload<typeof Page>>) {
  render(
    <ErrorBoundary FallbackComponent={PageErrorFallback}>
      <Suspense fallback="Loading">
        <Chunk />
      </Suspense>
    </ErrorBoundary>,
  );
}

afterEach(() => {
  sessionStorage.clear();
  vi.restoreAllMocks();
});

describe("lazyWithReload", () => {
  it("renders from the download preload started", async () => {
    const factory = vi.fn(async () => ({ default: Page }));
    const Chunk = lazyWithReload("page", factory);
    expect(Chunk.isLoaded()).toBe(false);
    Chunk.preload();
    Chunk.preload();
    await waitFor(() => expect(Chunk.isLoaded()).toBe(true));
    show(Chunk);
    expect(await screen.findByText("The page")).toBeInTheDocument();
    expect(factory).toHaveBeenCalledTimes(1);
  });

  it("tries again when a preload failed", async () => {
    const factory = vi
      .fn(async () => ({ default: Page }))
      .mockRejectedValueOnce(new Error("offline"));
    const Chunk = lazyWithReload("page", factory);
    Chunk.preload();
    await new Promise((resolve) => setTimeout(resolve));
    expect(Chunk.isLoaded()).toBe(false);
    show(Chunk);
    expect(await screen.findByText("The page")).toBeInTheDocument();
    expect(factory).toHaveBeenCalledTimes(2);
  });

  it("offers a reload, not a retry, once reloading hasn't helped", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    sessionStorage.setItem("lazy-reload:page", "1");
    show(
      lazyWithReload<typeof Page>("page", () =>
        Promise.reject(new Error("404")),
      ),
    );
    expect(
      await screen.findByRole("button", { name: "Reload page" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Try again" }),
    ).not.toBeInTheDocument();
  });

  it("reloads the first time, and stays loading until it has", async () => {
    // jsdom can't reload; it reports that as an error instead.
    vi.spyOn(console, "error").mockImplementation(() => {});
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    show(
      lazyWithReload<typeof Page>("page", () =>
        Promise.reject(new Error("404")),
      ),
    );
    await waitFor(() => expect(warn).toHaveBeenCalled());
    expect(sessionStorage.getItem("lazy-reload:page")).toBe("1");
    expect(screen.getByText("Loading")).toBeInTheDocument();
  });
});
