import type { Metadata } from "next";
import { Suspense } from "react";
import { Apps } from "@/components/apps/Apps";
import "./apps.css";

export const metadata: Metadata = { title: "Apps · APAS" };

export default function AppsPage() {
  return (
    <Suspense fallback={<p role="status">Opening Apps…</p>}>
      <Apps />
    </Suspense>
  );
}
