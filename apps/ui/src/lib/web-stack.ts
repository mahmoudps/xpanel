/** The one name of each web server setup. NGINX answers every request; the engine behind it runs the sites. */
const WEB_STACKS: Readonly<Record<string, string>> = {
  apache: 'NGINX + Apache',
  openlitespeed: 'NGINX + OpenLiteSpeed',
}

export function webStackName(engine: string): string {
  return WEB_STACKS[engine] ?? engine
}
