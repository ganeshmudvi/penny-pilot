// For the load balancer: this copy of the web server is up. The API answers for itself.
export const dynamic = "force-static";

export function GET() {
  return new Response("ok");
}
