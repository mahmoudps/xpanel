<?php
// Over HTTP with the given password: WebDAV for a file, and the administrator's interface for a group.
$call = function (string $method, string $path, string $password, ?string $body = null, array $headers = []) use ($app): array {
    $c = curl_init("http://shop.test$path");
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_CUSTOMREQUEST => $method, CURLOPT_USERPWD => "{$app['adminName']}:$password",
        CURLOPT_HTTPHEADER => ['OCS-APIRequest: true', 'Accept: application/json', ...$headers]]);
    $body === null || curl_setopt($c, CURLOPT_POSTFIELDS, $body);
    $said = curl_exec($c);
    return [curl_getinfo($c, CURLINFO_RESPONSE_CODE), (string) $said];
};
$password = $app['adminPassword'];
$file = "/remote.php/dav/files/{$app['adminName']}/kept.txt";
$groups = '/ocs/v2.php/cloud/groups';
[$status] = $call('GET', '/ocs/v2.php/cloud/user', "wrong-$password");
$status === 401 || xpanel_stop("a wrong password was answered with $status");
[$status, $said] = $call('GET', '/ocs/v2.php/cloud/user', $password);
$status === 200 || xpanel_stop("no sign-in: $status " . substr($said, 0, 300));
in_array('admin', json_decode($said, true)['ocs']['data']['groups'], true) || xpanel_stop("not an administrator: $said");
if ($app['proof'] === 'write') {
    [$status, $said] = $call('PUT', $file, $password, 'kept words', ['Content-Type: text/plain']);
    $status === 201 || xpanel_stop("the file was not taken: $status " . substr($said, 0, 300));
    [$status, $said] = $call('POST', $groups, $password, 'groupid=Kept');
    $status === 200 || xpanel_stop("the group was not made: $status " . substr($said, 0, 300));
    // An app and a theme of the person's own, which an update must carry over.
    mkdir('apps/kept/appinfo', 0755, true);
    file_put_contents('apps/kept/appinfo/info.xml', '<?xml version="1.0"?><info><id>kept</id><name>Kept</name><version>1.0.0</version></info>');
    mkdir('themes/kept');
    file_put_contents('themes/kept/kept.txt', 'kept');
}
[$status, $said] = $call('GET', $file, $password);
[$status, $said] === [200, 'kept words'] || xpanel_stop("the file is not there: $status " . substr($said, 0, 300));
is_file("{$app['data']}/{$app['adminName']}/files/kept.txt") || xpanel_stop('the file is not in the data folder');
in_array('Kept', json_decode($call('GET', $groups, $password)[1], true)['ocs']['data']['groups'], true) || xpanel_stop('the group is not there');
is_file('apps/kept/appinfo/info.xml') && is_file('themes/kept/kept.txt') || xpanel_stop('the added app or theme is not there');
$state = json_decode($call('GET', '/status.php', $password)[1], true);
($state['maintenance'] || $state['needsDbUpgrade']) && xpanel_stop('Nextcloud is not ready: ' . json_encode($state));
$name = json_decode($call('GET', '/ocs/v2.php/cloud/capabilities', $password)[1], true)['ocs']['data']['capabilities']['theming']['name'];
// It shows a name without what looks like a tag of HTML.
$name === strip_tags($app['title']) || xpanel_stop("the title is $name");
// The addresses without index.php, which its .htaccess serves.
[$status] = $call('GET', '/login', $password);
in_array($status, [200, 303], true) || xpanel_stop("/login answered $status");
// The scheduled job, from another folder, as a crontab runs it.
exec('cd / && ' . escapeshellarg($app['php']) . ' ' . escapeshellarg($app['folder'] . '/cron.php') . ' 2>&1', $words, $code);
$code === 0 || xpanel_stop("the scheduled job ended with $code: " . substr(implode("\n", $words), 0, 600));
