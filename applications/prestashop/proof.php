<?php
// Over HTTP, as a person would: sign in to the administration, write a page there, read it as a visitor.
$jar = tempnam(sys_get_temp_dir(), 'proof');
$at = '';
$call = function (string $url, ?array $post = null, int $expect = 200) use ($jar, &$at): string {
    $c = curl_init(str_starts_with($url, 'http') ? $url : 'http://shop.test/' . ltrim($url, '/'));
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_FOLLOWLOCATION => true, CURLOPT_COOKIEJAR => $jar, CURLOPT_COOKIEFILE => $jar]);
    $post === null || curl_setopt($c, CURLOPT_POSTFIELDS, http_build_query($post));
    $said = (string) curl_exec($c);
    $at = curl_getinfo($c, CURLINFO_EFFECTIVE_URL);
    curl_getinfo($c, CURLINFO_RESPONSE_CODE) === $expect || xpanel_stop("$url answered " . curl_getinfo($c, CURLINFO_RESPONSE_CODE) . ': ' . substr(strip_tags($said), 0, 800));
    return $said;
};
// The fields of the form that has a field named `$with`, as a browser would send them.
$fields = function (string $page, string $with): array {
    $read = new DOMDocument();
    @$read->loadHTML($page);
    $path = new DOMXPath($read);
    $form = $path->query("//form[.//*[@name='$with']]")->item(0) ?? xpanel_stop("no form with $with: " . substr(strip_tags($page), 0, 800));
    $pairs = [];
    foreach ($path->query('.//input[@name]|.//textarea[@name]|.//select[@name]', $form) as $field) {
        $type = $field->getAttribute('type');
        if (in_array($type, ['submit', 'button', 'file'], true) || in_array($type, ['checkbox', 'radio'], true) && !$field->hasAttribute('checked')) {
            continue;
        }
        if ($field->nodeName === 'select') {
            foreach ($path->query('.//option[@selected]', $field) as $chosen) {
                $pairs[] = urlencode($field->getAttribute('name')) . '=' . urlencode($chosen->getAttribute('value'));
            }
            continue;
        }
        $pairs[] = urlencode($field->getAttribute('name')) . '=' . urlencode($field->nodeName === 'textarea' ? $field->textContent : ($field->getAttribute('value') ?: ($type === 'checkbox' ? 'on' : '')));
    }
    parse_str(implode('&', $pairs), $sent);
    return $sent;
};
$link = fn (string $page, string $to): string => preg_match("~href=\"([^\"]*{$to}[^\"]*)\"~", $page, $found) ? html_entity_decode($found[1]) : xpanel_stop("no link to $to: " . substr(strip_tags($page), 0, 800));

$admin = 'admin' . $app['secretShort'] . '/';
$form = $call($admin);
$home = $call($at, ['email' => $app['adminEmail'], 'passwd' => $app['adminPassword'], 'submit_login' => ''] + $fields($form, 'passwd'));
!str_contains($home, 'name="passwd"') && str_contains($home, 'logout') || xpanel_stop('the administrator cannot sign in');
$list = $call($link($home, 'cms-pages/'));
if ($app['proof'] === 'write') {
    $edit = $call($link($list, 'cms-pages/new'));
    $page = $fields($edit, 'cms_page[title][1]');
    $page['cms_page'] = ['title' => [1 => 'Kept'], 'friendly_url' => [1 => 'kept'], 'content' => [1 => '<p>kept words</p>'], 'is_displayed' => '1'] + $page['cms_page'];
    $list = $call($at, $page);
    str_contains($list, 'Successful creation') && preg_match_all('~cms-pages/(\d+)/edit~', $list, $all) || xpanel_stop('no page: ' . substr(strip_tags($list), 0, 3000));
    file_put_contents('img/cms/kept.jpg', max(array_map(intval(...), $all[1])));
}
$id = $call('img/cms/kept.jpg');
ctype_digit($id) || xpanel_stop('the file is not there');
$seen = $call("index.php?controller=cms&id_cms=$id");
str_contains($seen, 'kept words') || xpanel_stop('the page is not there');
str_contains($seen, 'Proof Shop &amp; ') || xpanel_stop('the shop does not have its name');
$call('install/', null, 404);
$call('admin/', null, 404);
is_dir('modules/autoupgrade') && xpanel_stop('the update module was left behind');
unlink($jar);
