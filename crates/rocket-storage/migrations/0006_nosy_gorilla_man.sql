CREATE TABLE `bug_reports` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`title` text NOT NULL,
	`platform` text NOT NULL,
	`user_role` text NOT NULL,
	`route` text,
	`steps` text DEFAULT '[]' NOT NULL,
	`notes` text DEFAULT '' NOT NULL,
	`evidence` text DEFAULT '' NOT NULL,
	`status` text DEFAULT 'open' NOT NULL,
	`file_path` text NOT NULL,
	`created_at` integer NOT NULL,
	`updated_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade
);
