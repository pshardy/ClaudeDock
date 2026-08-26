// The rendered plan document.
//
// Two deliberate choices about what this does NOT do:
//
//   - No `rehype-raw`. react-markdown ignores raw HTML unless you add it, and
//     plan text is model-written, so leaving it off is the sanitization story.
//     Angle brackets in a plan are almost always Rust generics or shell
//     redirection inside a code fence anyway.
//   - No link navigation. A plan's links point at docs and issue trackers;
//     opening them inside this webview would replace the plan with a web page
//     and there is no way back. They open in the real browser instead.
//
// `remark-gfm` is not optional: most plans this renders contain GFM tables.

import { memo } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeHighlight from "rehype-highlight";
import { openUrl } from "@tauri-apps/plugin-opener";

/** Only hand the opener something that is plainly a web link. A relative or
 *  otherwise odd href in model-written text is rendered as plain text. */
function isSafeHref(href: string | undefined): href is string {
  if (!href) return false;
  return /^https?:\/\//i.test(href);
}

export const PlanMarkdown = memo(function PlanMarkdown({ md }: { md: string }) {
  return (
    <div className="plan-prose prose prose-sm max-w-none">
      <Markdown
        remarkPlugins={[remarkGfm]}
        rehypePlugins={[[rehypeHighlight, { detect: true, ignoreMissing: true }]]}
        components={{
          a({ href, children, ...props }) {
            if (!isSafeHref(href)) return <span {...props}>{children}</span>;
            return (
              <a
                {...props}
                href={href}
                title={href}
                onClick={(e) => {
                  e.preventDefault();
                  void openUrl(href);
                }}
              >
                {children}
              </a>
            );
          },
        }}
      >
        {md}
      </Markdown>
    </div>
  );
});
