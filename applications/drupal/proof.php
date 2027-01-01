<?php
// Over HTTP, as a person would: sign in, write a page, find it as a visitor.
$jar = tempnam(sys_get_temp_dir(), 'proof');
$call = function (string $path, ?array $post = null, bool $visitor = false) use ($jar): string {
    $c = curl_init("http://shop.test/$path");
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_FOLLOWLOCATION => true] + ($visitor ? [] : [CURLOPT_COOKIEJAR => $jar, CURLOPT_COOKIEFILE => $jar]));
    $post === null || curl_setopt($c, CURLOPT_POSTFIELDS, http_build_query($post));
    $said = curl_exec($c);
    curl_getinfo($c, CURLINFO_RESPONSE_CODE) === 200 || xpanel_stop("$path answered " . curl_getinfo($c, CURLINFO_RESPONSE_CODE) . ': ' . substr(strip_tags((string) $said), 0, 800));
    return $said;
};
/** What the form of that name carries hidden. */
$hidden = function (string $page, string $form): array {
    $document = new DOMDocument();
    @$document->loadHTML($page);
    $found = [];
    foreach ((new DOMXPath($document))->query("//form[.//input[@name='form_id' and @value='$form']]//input[@type='hidden']") as $input) {
        $found[$input->getAttribute('name')] = $input->getAttribute('value');
    }
    return $found ?: xpanel_stop("no form $form: " . substr(strip_tags($page), 0, 800));
};
$home = $call('user/login', ['name' => $app['adminName'], 'pass' => $app['adminPassword'], 'op' => 'Log in'] + $hidden($call('user/login'), 'user_login_form'));
str_contains($home, 'user/logout') || xpanel_stop('the administrator cannot sign in');
str_contains($call('admin/config/system/site-information'), 'value="' . htmlspecialchars($app['title']) . '"') || xpanel_stop('the title is not ' . $app['title']);
if ($app['proof'] === 'write') {
    // The standard profile has no content type any more; making one is the first thing a person does.
    $call('admin/structure/types/add', ['name' => 'Page', 'type' => 'page', 'op' => 'Save'] + $hidden($call('admin/structure/types/add'), 'node_type_add_form'));
    $call('node/add/page', ['title[0][value]' => 'kept words', 'status[value]' => 1, 'op' => 'Save'] + $hidden($call('node/add/page'), 'node_page_form'));
    file_put_contents('sites/default/files/kept.txt', 'kept');
}
str_contains($call('node/1', null, true), 'kept words') || xpanel_stop('the page is not there');
$call('sites/default/files/kept.txt', null, true) === 'kept' || xpanel_stop('the file is not there');
is_writable('sites/default/settings.php') && xpanel_stop('the settings can be written');
unlink($jar);
