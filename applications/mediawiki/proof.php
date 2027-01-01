<?php
// Over HTTP, as a person would: sign in with the given password, then write and read a page.
$jar = tempnam(sys_get_temp_dir(), 'proof');
$call = function (array $query, ?array $post = null) use ($jar): array {
    $c = curl_init('http://shop.test/api.php?' . http_build_query($query + ['format' => 'json']));
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_COOKIEJAR => $jar, CURLOPT_COOKIEFILE => $jar, CURLOPT_COOKIELIST => 'RELOAD']);
    $post === null || curl_setopt($c, CURLOPT_POSTFIELDS, http_build_query($post));
    $said = curl_exec($c);
    curl_setopt($c, CURLOPT_COOKIELIST, 'FLUSH');
    return json_decode($said, true) ?? xpanel_stop("no JSON: $said");
};
$token = $call(['action' => 'query', 'meta' => 'tokens', 'type' => 'login'])['query']['tokens']['logintoken'];
$signed = $call(['action' => 'clientlogin'], ['username' => $app['adminName'], 'password' => $app['adminPassword'], 'logintoken' => $token, 'loginreturnurl' => 'http://shop.test/']);
($signed['clientlogin']['status'] ?? '') === 'PASS' || xpanel_stop('no sign-in: ' . json_encode($signed));
if ($app['proof'] === 'write') {
    $token = $call(['action' => 'query', 'meta' => 'tokens'])['query']['tokens']['csrftoken'];
    $made = $call(['action' => 'edit'], ['title' => 'Kept', 'text' => 'kept words', 'token' => $token]);
    ($made['edit']['result'] ?? '') === 'Success' || xpanel_stop('no edit: ' . json_encode($made));
    file_put_contents('images/kept.txt', 'kept');
}
$page = $call(['action' => 'parse', 'page' => 'Kept', 'prop' => 'wikitext']);
($page['parse']['wikitext']['*'] ?? '') === 'kept words' || xpanel_stop('the page is not there');
is_file('images/kept.txt') || xpanel_stop('the file is not there');
unlink($jar);
