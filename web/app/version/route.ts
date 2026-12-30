// The build this server runs. A page left open compares it with its own to know that a newer version is out.
export const dynamic = "force-static";

export function GET() {
  return new Response(process.env.NEXT_PUBLIC_BUILD ?? "");
}
