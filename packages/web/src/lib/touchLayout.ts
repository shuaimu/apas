/**
 * Which layout a screen gets: the phone layout or the desktop one.
 *
 * A screen gets the phone layout when it is narrower than 768 CSS pixels, or
 * when it is a touch device: an iPhone, an iPad, a foldable such as the
 * iPhone Duo opened, or an Android phone or tablet. Width alone used to
 * decide, so an iPad mini or an opened iPhone Duo, both wider than 768, got
 * the desktop layout with its sidebar and hover controls. The owner's rule
 * (2026-12-10) is that every phone and tablet shows the mobile view.
 *
 * The device test runs once, before the first paint, in the inline script
 * `TOUCH_LAYOUT_SCRIPT` that `app/layout.tsx` puts in the page. It sets
 * `TOUCH_LAYOUT_CLASS` on `<html>`. Everything else reads that class:
 * `useMobileLayout` in `lib/mobileLayout.ts`, and the `md:`, `lg:`, `xl:`
 * and `max-lg:` variants in `app/globals.css`, which do not apply under it.
 * A device keeps its class for the life of the page: an iPad that gains a
 * trackpad still gets the mobile view.
 */
export const TOUCH_LAYOUT_CLASS = "touch-layout";

/** Narrower than the desktop layout's 768 px, whatever the device. */
export const NARROW_LAYOUT_QUERY = "(max-width: 767px)";

/**
 * Whether this is a touch device that gets the phone layout at any width.
 *
 * - iPhone, iPad, iPod and Android by their user agent;
 * - an iPad that asks for desktop sites, which is the default and sends a
 *   Mac's user agent: Macs report no touch points, iPads five;
 * - any other device whose primary pointer is a finger, such as Android
 *   Chrome in desktop mode.
 *
 * A laptop with a touch screen keeps the desktop layout: its primary pointer
 * is the trackpad or mouse.
 *
 * This source is also the inline script's, so it must stay plain ES5 that
 * runs before any bundle: no imports, no arrow functions.
 */
export const TOUCH_LAYOUT_DETECT = `function(n,w){
var u=(n&&n.userAgent)||"";
if(/iPhone|iPad|iPod|Android/i.test(u))return true;
if(/Macintosh/.test(u)&&n.maxTouchPoints>1)return true;
return !!(w&&w.matchMedia&&w.matchMedia("(pointer: coarse)").matches);
}`;

/** Put in `<head>`/`<body>` before the page paints. */
export const TOUCH_LAYOUT_SCRIPT = `(function(){try{if((${TOUCH_LAYOUT_DETECT})(navigator,window))document.documentElement.classList.add("${TOUCH_LAYOUT_CLASS}")}catch(e){}})()`;
