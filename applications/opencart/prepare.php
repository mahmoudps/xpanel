<?php
// OpenCart's own updater puts the new administration into the folder it was renamed to; so does this.
// The person may have given it another name in OpenCart since the installation.
$admin = null;
foreach (glob('*/config.php') as $file) {
    if (preg_match("/^define\\('APPLICATION', 'Admin'\\);/m", file_get_contents($file))) {
        $admin = dirname($file);
    }
}
$admin !== null || xpanel_stop('the administration folder of OpenCart was not found: no folder has its config.php');
if ($admin !== 'admin') {
    xpanel_move("{$app['new']}/admin", "{$app['new']}/$admin");
}
