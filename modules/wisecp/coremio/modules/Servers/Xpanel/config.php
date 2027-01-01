<?php

return [
    'name' => 'xPanel',
    'type' => 'hosting',
    // The token stands in the access hash: the password column is too short for it.
    'use-access-hash' => true,
    'require-access-hash' => true,
    'use-test-connection' => true,
    'use-port' => true,
    'not-secure-port' => 2087,
    'secure-port' => 2087,
    'service-relationship' => 'domain',
];
