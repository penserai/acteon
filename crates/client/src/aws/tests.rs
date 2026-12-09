use super::{autoscaling, ec2, eventbridge, lambda, s3, sns, sqs};
use std::collections::HashMap;

#[test]
fn sns_publish_basic() {
    let a = sns::publish().message("hello world").build();

    assert_eq!(a.provider.as_str(), "aws-sns");
    assert_eq!(a.action_type, "publish");
    assert_eq!(a.payload["message"], "hello world");
}

#[test]
fn sns_publish_with_options() {
    let a = sns::publish()
        .message("alert")
        .subject("Important")
        .topic_arn("arn:aws:sns:us-east-1:123456789012:my-topic")
        .message_group_id("group-1")
        .message_dedup_id("dedup-1")
        .dedup_key("action-dedup")
        .build();

    assert_eq!(a.payload["subject"], "Important");
    assert_eq!(
        a.payload["topic_arn"],
        "arn:aws:sns:us-east-1:123456789012:my-topic"
    );
    assert_eq!(a.payload["message_group_id"], "group-1");
    assert_eq!(a.payload["message_dedup_id"], "dedup-1");
    assert_eq!(a.dedup_key.as_deref(), Some("action-dedup"));
}

#[test]
#[should_panic(expected = "SNS message must be set")]
fn sns_panics_without_message() {
    sns::publish().build();
}

#[test]
fn lambda_invoke_basic() {
    let a = lambda::invoke()
        .payload(serde_json::json!({"key": "value"}))
        .build();

    assert_eq!(a.provider.as_str(), "aws-lambda");
    assert_eq!(a.action_type, "invoke");
    assert_eq!(a.payload["payload"]["key"], "value");
}

#[test]
fn lambda_invoke_with_options() {
    let a = lambda::invoke()
        .function_name("my-function")
        .payload(serde_json::json!({}))
        .invocation_type("Event")
        .build();

    assert_eq!(a.payload["function_name"], "my-function");
    assert_eq!(a.payload["invocation_type"], "Event");
}

#[test]
fn eventbridge_put_event() {
    let a = eventbridge::put_event()
        .source("com.myapp")
        .detail_type("OrderCreated")
        .detail(serde_json::json!({"order_id": "123"}))
        .resources(vec!["arn:aws:resource:1".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-eventbridge");
    assert_eq!(a.action_type, "put_event");
    assert_eq!(a.payload["source"], "com.myapp");
    assert_eq!(a.payload["detail_type"], "OrderCreated");
    assert_eq!(a.payload["detail"]["order_id"], "123");
    assert_eq!(a.payload["resources"][0], "arn:aws:resource:1");
}

#[test]
#[should_panic(expected = "EventBridge source must be set")]
fn eventbridge_panics_without_source() {
    eventbridge::put_event().detail_type("X").build();
}

#[test]
#[should_panic(expected = "EventBridge detail_type must be set")]
fn eventbridge_panics_without_detail_type() {
    eventbridge::put_event().source("src").build();
}

#[test]
fn sqs_send_message_basic() {
    let a = sqs::send_message()
        .message_body(r#"{"event":"test"}"#)
        .build();

    assert_eq!(a.provider.as_str(), "aws-sqs");
    assert_eq!(a.action_type, "send_message");
    assert_eq!(a.payload["message_body"], r#"{"event":"test"}"#);
}

#[test]
fn sqs_send_message_with_options() {
    let a = sqs::send_message()
        .message_body("hello")
        .queue_url("https://sqs.us-east-1.amazonaws.com/123456789012/my-queue")
        .delay_seconds(10)
        .message_group_id("g1")
        .message_dedup_id("d1")
        .build();

    assert_eq!(
        a.payload["queue_url"],
        "https://sqs.us-east-1.amazonaws.com/123456789012/my-queue"
    );
    assert_eq!(a.payload["delay_seconds"], 10);
    assert_eq!(a.payload["message_group_id"], "g1");
    assert_eq!(a.payload["message_dedup_id"], "d1");
}

#[test]
#[should_panic(expected = "SQS message_body must be set")]
fn sqs_panics_without_body() {
    sqs::send_message().build();
}

#[test]
fn s3_put_object_basic() {
    let a = s3::put_object()
        .key("path/to/file.txt")
        .body("file contents")
        .build();

    assert_eq!(a.provider.as_str(), "aws-s3");
    assert_eq!(a.action_type, "put_object");
    assert_eq!(a.payload["key"], "path/to/file.txt");
    assert_eq!(a.payload["body"], "file contents");
}

#[test]
fn s3_put_object_with_options() {
    let mut meta = HashMap::new();
    meta.insert("author".to_string(), "test".to_string());

    let a = s3::put_object()
        .bucket("my-bucket")
        .key("data.json")
        .body(r#"{"key":"value"}"#)
        .content_type("application/json")
        .metadata(meta)
        .build();

    assert_eq!(a.payload["bucket"], "my-bucket");
    assert_eq!(a.payload["content_type"], "application/json");
    assert_eq!(a.payload["metadata"]["author"], "test");
}

#[test]
fn s3_get_object() {
    let a = s3::get_object()
        .bucket("my-bucket")
        .key("path/file.txt")
        .build();

    assert_eq!(a.action_type, "get_object");
    assert_eq!(a.payload["bucket"], "my-bucket");
    assert_eq!(a.payload["key"], "path/file.txt");
}

#[test]
fn s3_delete_object() {
    let a = s3::delete_object().key("path/file.txt").build();

    assert_eq!(a.action_type, "delete_object");
    assert_eq!(a.payload["key"], "path/file.txt");
}

#[test]
#[should_panic(expected = "S3 object key must be set")]
fn s3_panics_without_key() {
    s3::put_object().build();
}

// =========================================================================
// EC2 tests
// =========================================================================

#[test]
fn ec2_start_instances_basic() {
    let a = ec2::start_instances()
        .instance_ids(vec!["i-abc123".to_string(), "i-def456".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "start_instances");
    assert_eq!(a.payload["instance_ids"][0], "i-abc123");
    assert_eq!(a.payload["instance_ids"][1], "i-def456");
}

#[test]
fn ec2_stop_instances_with_options() {
    let a = ec2::stop_instances()
        .instance_ids(vec!["i-abc123".to_string()])
        .hibernate(true)
        .force(true)
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "stop_instances");
    assert_eq!(a.payload["instance_ids"][0], "i-abc123");
    assert_eq!(a.payload["hibernate"], true);
    assert_eq!(a.payload["force"], true);
}

#[test]
fn ec2_run_instances_basic() {
    let a = ec2::run_instances()
        .image_id("ami-12345678")
        .instance_type("t3.micro")
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "run_instances");
    assert_eq!(a.payload["image_id"], "ami-12345678");
    assert_eq!(a.payload["instance_type"], "t3.micro");
}

#[test]
fn ec2_run_instances_with_all_options() {
    let mut tags = HashMap::new();
    tags.insert("env".to_string(), "staging".to_string());

    let a = ec2::run_instances()
        .image_id("ami-12345678")
        .instance_type("t3.micro")
        .min_count(2)
        .max_count(5)
        .key_name("my-key")
        .security_group_ids(vec!["sg-111".to_string(), "sg-222".to_string()])
        .subnet_id("subnet-aaa")
        .user_data("IyEvYmluL2Jhc2g=")
        .tags(tags)
        .iam_instance_profile("arn:aws:iam::123:instance-profile/app")
        .dedup_key("run-dedup")
        .build();

    assert_eq!(a.payload["min_count"], 2);
    assert_eq!(a.payload["max_count"], 5);
    assert_eq!(a.payload["key_name"], "my-key");
    assert_eq!(a.payload["security_group_ids"][0], "sg-111");
    assert_eq!(a.payload["security_group_ids"][1], "sg-222");
    assert_eq!(a.payload["subnet_id"], "subnet-aaa");
    assert_eq!(a.payload["user_data"], "IyEvYmluL2Jhc2g=");
    assert_eq!(a.payload["tags"]["env"], "staging");
    assert_eq!(
        a.payload["iam_instance_profile"],
        "arn:aws:iam::123:instance-profile/app"
    );
    assert_eq!(a.dedup_key.as_deref(), Some("run-dedup"));
}

#[test]
fn ec2_attach_volume() {
    let a = ec2::attach_volume()
        .volume_id("vol-abc123")
        .instance_id("i-def456")
        .device("/dev/sdf")
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "attach_volume");
    assert_eq!(a.payload["volume_id"], "vol-abc123");
    assert_eq!(a.payload["instance_id"], "i-def456");
    assert_eq!(a.payload["device"], "/dev/sdf");
}

#[test]
fn ec2_detach_volume() {
    let a = ec2::detach_volume()
        .volume_id("vol-abc123")
        .instance_id("i-def456")
        .device("/dev/sdf")
        .force(true)
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "detach_volume");
    assert_eq!(a.payload["volume_id"], "vol-abc123");
    assert_eq!(a.payload["instance_id"], "i-def456");
    assert_eq!(a.payload["device"], "/dev/sdf");
    assert_eq!(a.payload["force"], true);
}

#[test]
fn ec2_describe_instances() {
    let a = ec2::describe_instances()
        .instance_ids(vec!["i-abc123".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "describe_instances");
    assert_eq!(a.payload["instance_ids"][0], "i-abc123");
}

#[test]
fn ec2_hibernate_instances() {
    let a = ec2::hibernate_instances()
        .instance_ids(vec!["i-abc123".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "hibernate_instances");
    assert_eq!(a.payload["instance_ids"][0], "i-abc123");
}

#[test]
fn ec2_reboot_instances() {
    let a = ec2::reboot_instances()
        .instance_ids(vec!["i-abc123".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "reboot_instances");
    assert_eq!(a.payload["instance_ids"][0], "i-abc123");
}

#[test]
fn ec2_terminate_instances() {
    let a = ec2::terminate_instances()
        .instance_ids(vec!["i-abc123".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-ec2");
    assert_eq!(a.action_type, "terminate_instances");
    assert_eq!(a.payload["instance_ids"][0], "i-abc123");
}

#[test]
#[should_panic(expected = "EC2 instance_ids must not be empty")]
fn ec2_panics_without_instance_ids() {
    ec2::start_instances().build();
}

#[test]
#[should_panic(expected = "EC2 image_id must be set")]
fn ec2_run_panics_without_image_id() {
    ec2::run_instances().instance_type("t3.micro").build();
}

// =========================================================================
// Auto Scaling tests
// =========================================================================

#[test]
fn asg_describe_groups() {
    let a = autoscaling::describe_groups()
        .group_names(vec!["my-asg".to_string()])
        .build();

    assert_eq!(a.provider.as_str(), "aws-autoscaling");
    assert_eq!(a.action_type, "describe_auto_scaling_groups");
    assert_eq!(a.payload["auto_scaling_group_names"][0], "my-asg");
}

#[test]
fn asg_set_desired_capacity() {
    let a = autoscaling::set_desired_capacity()
        .group_name("my-asg")
        .desired_capacity(5)
        .honor_cooldown(true)
        .build();

    assert_eq!(a.provider.as_str(), "aws-autoscaling");
    assert_eq!(a.action_type, "set_desired_capacity");
    assert_eq!(a.payload["auto_scaling_group_name"], "my-asg");
    assert_eq!(a.payload["desired_capacity"], 5);
    assert_eq!(a.payload["honor_cooldown"], true);
}

#[test]
fn asg_update_group() {
    let a = autoscaling::update_group()
        .group_name("my-asg")
        .min_size(2)
        .max_size(10)
        .desired_capacity(5)
        .default_cooldown(300)
        .health_check_type("ELB")
        .health_check_grace_period(120)
        .build();

    assert_eq!(a.provider.as_str(), "aws-autoscaling");
    assert_eq!(a.action_type, "update_auto_scaling_group");
    assert_eq!(a.payload["auto_scaling_group_name"], "my-asg");
    assert_eq!(a.payload["min_size"], 2);
    assert_eq!(a.payload["max_size"], 10);
    assert_eq!(a.payload["desired_capacity"], 5);
    assert_eq!(a.payload["default_cooldown"], 300);
    assert_eq!(a.payload["health_check_type"], "ELB");
    assert_eq!(a.payload["health_check_grace_period"], 120);
}

#[test]
#[should_panic(expected = "Auto Scaling group_name must be set")]
fn asg_panics_without_group_name() {
    autoscaling::set_desired_capacity()
        .desired_capacity(5)
        .build();
}
