-- Collapse duplicate workspaces per project (created by concurrent lazy creation) before the unique index.
UPDATE `tabs` SET `space_id` = (SELECT MIN(s2.`id`) FROM `spaces` s2 WHERE s2.`project_id` = (SELECT `project_id` FROM `spaces` WHERE `id` = `tabs`.`space_id`)) WHERE `space_id` IN (SELECT `id` FROM `spaces` WHERE `project_id` IS NOT NULL);
--> statement-breakpoint
DELETE FROM `spaces` WHERE `project_id` IS NOT NULL AND `id` NOT IN (SELECT MIN(`id`) FROM `spaces` WHERE `project_id` IS NOT NULL GROUP BY `project_id`);
--> statement-breakpoint
CREATE UNIQUE INDEX `spaces_project_id_idx` ON `spaces` (`project_id`);
