import type { Metadata, Viewport } from "next";
import "./globals.css";
import { Toaster } from "@/components/Toaster";
import { JobConnection } from "@/components/jobs/JobConnection";
import { TOUCH_LAYOUT_SCRIPT } from "@/lib/touchLayout";

export const metadata: Metadata = {
  title: "APAS · Apps and coding agents",
  description: "Build, test and run apps on your machines. Work with coding agents in your projects.",
  manifest: "/manifest.json",
  icons: {
    icon: [
      { url: "/favicon.svg", type: "image/svg+xml" },
      { url: "/icon-32.png", sizes: "32x32", type: "image/png" },
    ],
    shortcut: "/icon-32.png",
    apple: [{ url: "/apple-touch-icon.png", sizes: "180x180", type: "image/png" }],
  },
  appleWebApp: {
    capable: true,
    statusBarStyle: "default",
    title: "APAS",
  },
  formatDetection: {
    telephone: false,
  },
  // Next.js 15 and later turn `appleWebApp.capable` into the standard
  // `mobile-web-app-capable` tag only. iOS keys a Home Screen icon's
  // full-screen mode on the Apple tag, so without it the icon opened with
  // Safari's address bar.
  other: {
    "apple-mobile-web-app-capable": "yes",
  },
};

export const viewport: Viewport = {
  width: "device-width",
  initialScale: 1,
  themeColor: "#7c3aed",
  viewportFit: "cover", // Required for iOS safe area handling
};

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode;
}>) {
  return (
    <html lang="en" suppressHydrationWarning>
      <body className="antialiased">
        {/* Marks a phone or tablet before first paint, so it gets the phone
            layout at any width (lib/touchLayout.ts); without it an iPad or
            an opened iPhone Duo would paint the desktop layout first. */}
        <script dangerouslySetInnerHTML={{ __html: TOUCH_LAYOUT_SCRIPT }} />
        {/* Applied before first paint. Without this the page renders in the
            default theme and then snaps to the chosen one on hydration, which
            is very visible on a dark theme. Inline and synchronous on purpose;
            it must run before the body is painted. Mirrors `applyTheme` in
            lib/theme.ts — keep the two in step. */}
        <script
          dangerouslySetInnerHTML={{
            __html: `(function(){try{
var t=localStorage.getItem('apas_theme')||'system';
var d=window.matchMedia&&window.matchMedia('(prefers-color-scheme: dark)').matches;
var isDark=t==='dark'||t==='solarized-dark'||(t==='system'&&d);
var r=document.documentElement;
r.classList.toggle('dark',isDark);
if(t==='system'){r.removeAttribute('data-theme')}else{r.setAttribute('data-theme',t)}
}catch(e){}})()`,
          }}
        />
        <JobConnection />
        {children}
        <Toaster />
      </body>
    </html>
  );
}
