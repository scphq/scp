import { DocPage, docMetadata } from "../doc-page";

export const dynamic = "force-static";

export const metadata = docMetadata("whats-new");

export default function Page() {
  return <DocPage slug="whats-new" />;
}
