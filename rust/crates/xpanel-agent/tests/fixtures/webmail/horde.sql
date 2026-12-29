-- An address book file of Horde 5.2, made by Turba's own migrations and filled by Horde's own programs.
CREATE TABLE "turba_objects" (
  "object_id" varchar(32) NOT NULL,
  "owner_id" varchar(255) NOT NULL,
  "object_type" varchar(255) NOT NULL DEFAULT 'Object',
  "object_uid" varchar(255),
  "object_members" text,
  "object_firstname" varchar(255),
  "object_lastname" varchar(255),
  "object_middlenames" varchar(255),
  "object_nameprefix" varchar(32),
  "object_namesuffix" varchar(32),
  "object_alias" varchar(32),
  "object_photo" blob,
  "object_phototype" varchar(10),
  "object_bday" varchar(10),
  "object_homestreet" varchar(255),
  "object_homepob" varchar(10),
  "object_homecity" varchar(255),
  "object_homeprovince" varchar(255),
  "object_homepostalcode" varchar(10),
  "object_homecountry" varchar(255),
  "object_workstreet" varchar(255),
  "object_workpob" varchar(10),
  "object_workcity" varchar(255),
  "object_workprovince" varchar(255),
  "object_workpostalcode" varchar(10),
  "object_workcountry" varchar(255),
  "object_tz" varchar(32),
  "object_geo" varchar(255),
  "object_email" varchar(255),
  "object_homephone" varchar(25),
  "object_workphone" varchar(25),
  "object_cellphone" varchar(25),
  "object_fax" varchar(25),
  "object_pager" varchar(25),
  "object_title" varchar(255),
  "object_role" varchar(255),
  "object_logo" blob,
  "object_logotype" varchar(10),
  "object_company" varchar(255),
  "object_category" varchar(80),
  "object_notes" text,
  "object_url" varchar(255),
  "object_freebusyurl" varchar(255),
  "object_pgppublickey" text,
  "object_smimepublickey" text,
  "object_anniversary" varchar(10),
  "object_department" varchar(255),
  "object_spouse" varchar(255),
  "object_homefax" varchar(25),
  "object_nickname" varchar(255),
  "object_assistantphone" varchar(25),
  "object_imaddress" varchar(255),
  "object_imaddress2" varchar(255),
  "object_imaddress3" varchar(255),
  "object_homephone2" varchar(25),
  "object_carphone" varchar(25),
  "object_workphone2" varchar(25),
  "object_radiophone" varchar(25),
  "object_companyphone" varchar(25),
  "object_otherstreet" varchar(255),
  "object_otherpob" varchar(10),
  "object_othercity" varchar(255),
  "object_otherprovince" varchar(255),
  "object_otherpostalcode" varchar(10),
  "object_othercountry" varchar(255),
  "object_yomifirstname" varchar(255),
  "object_yomilastname" varchar(255),
  "object_manager" varchar(255)
, "object_assistant" varchar(255), "object_workemail" varchar(255), "object_homeemail" varchar(255));
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_email", "object_company") VALUES ('5C3hb-Wyegob3jzo8ZNFxjP', 'info@shop.example', 'Object', '20261229105701.6TxEwOx3WynVOx7i4KSAHCb@127.0.0.1', '', '', 'co@two.example', 'Only Company');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_email", "object_company") VALUES ('EQLBjF-j4ZmA_oDnsUNlmXD', 'both@shop.example', 'Object', '20261229105714.zeDqS_CLZ3TaX1xVR6LayLZ@127.0.0.1', '', '', 'co@two.example', 'Only Company');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_email", "object_workphone") VALUES ('HZF8rDuSq1XxQlI_G9p0FtL', 'RKej7GD5kYz2oScaXg7QxQF', 'Object', '20261229105713.VOrjl3gkBd4mNSyswqhFT3a@127.0.0.1', 'Client', 'One', 'client@two.example', '55');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_members", "object_lastname") VALUES ('JKLhYMrsXBKSE2tGiRfeIk5', 'info@shop.example', 'Group', '20261229105701.mxSWC4D2X7qa9Xb_wUxAB0_@127.0.0.1', 'a:2:{i:0;s:23:"tE8A916uQM77NwRp8vIr11x";i:1;s:23:"W0ttmkG8t28MBYjEWSBF4SA";}', 'فريق');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_bday", "object_homestreet", "object_homecity", "object_email", "object_workphone", "object_cellphone", "object_title", "object_company", "object_notes", "object_url", "object_department") VALUES ('T9AJy0bRctfcYHyXbeKBkMf', 'both@shop.example', 'Object', '20261229105714.yttG9-lgAipm6lQ072MxmKj@127.0.0.1', 'Laila', 'خليل', '1990-02-03', 'شارع 1', 'رام الله', 'laila@elsewhere.example', '02 111 2222', '+970 59 000 0001', 'مديرة', 'شركة المثال', 'سطر أول
سطر ثان, و; فاصلة', 'https://elsewhere.example/', 'المبيعات');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_bday", "object_homestreet", "object_homecity", "object_email", "object_workphone", "object_cellphone", "object_title", "object_company", "object_notes", "object_url", "object_department") VALUES ('tE8A916uQM77NwRp8vIr11x', 'info@shop.example', 'Object', '20261229105701.Cyvul_WO6HWhHc9Cn15pycC@127.0.0.1', 'Laila', 'خليل', '1990-02-03', 'شارع 1', 'رام الله', 'laila@elsewhere.example', '02 111 2222', '+970 59 000 0001', 'مديرة', 'شركة المثال', 'سطر أول
سطر ثان, و; فاصلة', 'https://elsewhere.example/', 'المبيعات');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_email", "object_homephone") VALUES ('TGyzLsB1ItVB_HSEBZBaO_k', 'both@shop.example', 'Object', '20261229105714.ioX-WE8mRjrTZtmL7wINQyU@127.0.0.1', 'Omar', '', 'omar@one.example', '123');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_firstname", "object_lastname", "object_email", "object_homephone") VALUES ('W0ttmkG8t28MBYjEWSBF4SA', 'info@shop.example', 'Object', '20261229105701.BXbY9jA79P9H_FXx-2NjI-Y@127.0.0.1', 'Omar', '', 'omar@one.example', '123');
INSERT INTO turba_objects ("object_id", "owner_id", "object_type", "object_uid", "object_members", "object_lastname") VALUES ('zoTFE_JH1KJXqg4K0Q9Lv60', 'both@shop.example', 'Group', '20261229105714.PGuA0zLxrIH6_fjdldcQzS8@127.0.0.1', 'a:2:{i:0;s:23:"T9AJy0bRctfcYHyXbeKBkMf";i:1;s:23:"TGyzLsB1ItVB_HSEBZBaO_k";}', 'فريق');
CREATE TABLE "turba_shares" (
  "share_id" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL NOT NULL,
  "share_name" varchar(255) NOT NULL,
  "share_owner" varchar(255) NOT NULL,
  "share_flags" int NOT NULL DEFAULT 0,
  "perm_creator" int NOT NULL DEFAULT 0,
  "perm_default" int NOT NULL DEFAULT 0,
  "perm_guest" int NOT NULL DEFAULT 0,
  "attribute_name" varchar(255) NOT NULL,
  "attribute_desc" varchar(255),
  "attribute_params" text
, "share_parents" text);
CREATE TABLE "turba_sharesng" (
  "share_id" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
  "share_name" varchar(255) NOT NULL,
  "share_owner" varchar(255),
  "share_flags" int NOT NULL DEFAULT 0,
  "perm_creator_2" boolean NOT NULL DEFAULT 0,
  "perm_creator_4" boolean NOT NULL DEFAULT 0,
  "perm_creator_8" boolean NOT NULL DEFAULT 0,
  "perm_creator_16" boolean NOT NULL DEFAULT 0,
  "perm_default_2" boolean NOT NULL DEFAULT 0,
  "perm_default_4" boolean NOT NULL DEFAULT 0,
  "perm_default_8" boolean NOT NULL DEFAULT 0,
  "perm_default_16" boolean NOT NULL DEFAULT 0,
  "perm_guest_2" boolean NOT NULL DEFAULT 0,
  "perm_guest_4" boolean NOT NULL DEFAULT 0,
  "perm_guest_8" boolean NOT NULL DEFAULT 0,
  "perm_guest_16" boolean NOT NULL DEFAULT 0,
  "attribute_name" varchar(255) NOT NULL,
  "attribute_desc" varchar(255),
  "attribute_params" text
, "share_parents" text);
INSERT INTO turba_sharesng ("share_id", "share_name", "share_owner", "share_flags", "perm_creator_2", "perm_creator_4", "perm_creator_8", "perm_creator_16", "perm_default_2", "perm_default_4", "perm_default_8", "perm_default_16", "perm_guest_2", "perm_guest_4", "perm_guest_8", "perm_guest_16", "attribute_name", "attribute_params") VALUES (1, 'VfpkChiWFHhKSOH4rFzEQIA', 'info@shop.example', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 'Address book of info@shop.example', 'a:3:{s:6:"source";s:8:"localsql";s:7:"default";b:1;s:4:"name";s:17:"info@shop.example";}');
INSERT INTO turba_sharesng ("share_id", "share_name", "share_owner", "share_flags", "perm_creator_2", "perm_creator_4", "perm_creator_8", "perm_creator_16", "perm_default_2", "perm_default_4", "perm_default_8", "perm_default_16", "perm_guest_2", "perm_guest_4", "perm_guest_8", "perm_guest_16", "attribute_name", "attribute_params") VALUES (2, 'RKej7GD5kYz2oScaXg7QxQF', 'info@shop.example', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 'العملاء', 'a:2:{s:6:"source";s:8:"localsql";s:4:"name";s:23:"RKej7GD5kYz2oScaXg7QxQF";}');
INSERT INTO turba_sharesng ("share_id", "share_name", "share_owner", "share_flags", "perm_creator_2", "perm_creator_4", "perm_creator_8", "perm_creator_16", "perm_default_2", "perm_default_4", "perm_default_8", "perm_default_16", "perm_guest_2", "perm_guest_4", "perm_guest_8", "perm_guest_16", "attribute_name", "attribute_params") VALUES (3, 'AQe8gJOUaZ_cPjDyARgbL92', 'both@shop.example', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 'Address book of both@shop.example', 'a:3:{s:6:"source";s:8:"localsql";s:7:"default";b:1;s:4:"name";s:17:"both@shop.example";}');
