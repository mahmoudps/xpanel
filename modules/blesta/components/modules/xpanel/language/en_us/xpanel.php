<?php

/** The texts are the ones of every billing module; Blesta reads them under the name of this one. */
foreach (require dirname(__DIR__, 2) . '/lib/en.php' as $xpanel_key => $xpanel_text) {
    $lang["Xpanel.$xpanel_key"] = $xpanel_text;
}
