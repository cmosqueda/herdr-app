CREATE TABLE `github_accounts` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`github_user_id` integer NOT NULL,
	`login` text NOT NULL,
	`name` text DEFAULT '' NOT NULL,
	`avatar_url` text DEFAULT '' NOT NULL,
	`token_encrypted` text NOT NULL,
	`scopes` text DEFAULT '' NOT NULL,
	`auth_method` text NOT NULL,
	`created_at` integer NOT NULL,
	`updated_at` integer NOT NULL
);
--> statement-breakpoint
CREATE UNIQUE INDEX `github_accounts_github_user_id_unique` ON `github_accounts` (`github_user_id`);--> statement-breakpoint
CREATE TABLE `repos` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`account_id` integer,
	`owner` text NOT NULL,
	`name` text NOT NULL,
	`full_name` text NOT NULL,
	`default_branch` text DEFAULT 'main' NOT NULL,
	`html_url` text DEFAULT '' NOT NULL,
	`is_private` integer DEFAULT false NOT NULL,
	`local_path` text,
	`sync_cursor` text DEFAULT '{}' NOT NULL,
	`last_synced_at` integer,
	`created_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`account_id`) REFERENCES `github_accounts`(`id`) ON UPDATE no action ON DELETE set null
);
--> statement-breakpoint
CREATE UNIQUE INDEX `repos_project_full_name_idx` ON `repos` (`project_id`,`full_name`);