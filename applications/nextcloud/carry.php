<?php
// The apps and themes people added live beside the shipped ones, so they go over to the new files, as
// Nextcloud's manual for an update by hand asks. An app Nextcloud itself shipped and dropped does not.
$shipped = json_decode(file_get_contents('core/shipped.json'), true)['shippedApps']
    ?? xpanel_stop('core/shipped.json of the installed Nextcloud cannot be read');
foreach (['apps' => $shipped, 'themes' => []] as $folder => $dropped) {
    foreach (array_diff(scandir($folder), ['.', '..'], $dropped) as $name) {
        if (!file_exists("{$app['new']}/$folder/$name")) {
            xpanel_move("$folder/$name", "{$app['new']}/$folder/$name");
        }
    }
}
