//! The GraphQL documents the original sends, field for field.
//!
//! Each constant is the text of one operation from
//! `packages/source-control-github/src/server/pullRequestReads.graphql`,
//! `pullRequestReviews.graphql`, `pullRequestMutations.graphql` or
//! `pullRequestListings.graphql`. Fields a method does not read are left out only where the
//! original leaves them out too, because an unknown field fails a whole read on an older GitHub
//! Enterprise Server and a missing one changes what the reply can carry.

/// `query RoutingIdentityViewer`.
pub const ROUTING_IDENTITY: &str = "query RoutingIdentityViewer { viewer { databaseId login } }";

/// The listing row every listing shares, `fragment PullRequestRow on PullRequest`.
const ROW: &str = "fragment PullRequestRow on PullRequest { \
stack @include(if: $stacks) { number size baseRefName } \
stackEntry @include(if: $stacks) { position } \
number title url author { __typename login avatarUrl ... on User { name } } \
headRefName baseRefName state isDraft mergeable reviewDecision \
latestReviews(first: 20) { nodes { state isMinimized author { __typename login } } } \
additions @include(if: $stats) deletions @include(if: $stats) \
createdAt updatedAt mergedAt repository { nameWithOwner } \
reviewRequests(first: 20) { nodes { requestedReviewer { __typename ... on User { login } ... on Team { slug } } } } \
labels(first: 20) { nodes { name color description } } \
commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } }";

/// `query PullRequestSearch`: every repository one search covers.
pub fn pull_request_search() -> String {
    format!(
        "query PullRequestSearch($q: String!, $first: Int!, $after: String, $stacks: Boolean!, \
$stats: Boolean!) {{ search(query: $q, type: ISSUE, first: $first, after: $after) {{ \
pageInfo {{ hasNextPage endCursor }} nodes {{ __typename ...PullRequestRow }} }} }} {ROW}"
    )
}

/// `fragment CheckContext on StatusCheckRollupContext`.
const CHECK_CONTEXT: &str = "fragment CheckContext on StatusCheckRollupContext { \
... on StatusContext { context state targetUrl createdAt description \
isRequired(pullRequestNumber: $number) @include(if: $required) } \
... on CheckRun { name status conclusion startedAt completedAt detailsUrl \
isRequired(pullRequestNumber: $number) @include(if: $required) \
checkSuite { workflowRun { event runNumber workflow { id name } } } } }";

/// `query PullRequestCore`: the detail with the viewer's standing on it.
pub fn pull_request_core() -> String {
    format!(
        "query PullRequestCore($owner: String!, $name: String!, $number: Int!, $headRef: String!, \
$required: Boolean!, $requestedReviewers: Int!, $mergeQueue: Boolean!) {{ \
repository(owner: $owner, name: $name) {{ \
mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed autoMergeAllowed viewerPermission \
pullRequest(number: $number) {{ \
id number title url body state isDraft mergeable mergeStateStatus reviewDecision \
additions deletions changedFiles createdAt updatedAt mergedAt \
mergeCommit {{ oid }} \
mergedBy {{ login avatarUrl ... on User {{ name }} }} \
closedAt headRefName baseRefName headRefOid isCrossRepository maintainerCanModify \
headRepositoryOwner {{ __typename login }} \
headRepository {{ nameWithOwner viewerPermission }} \
headRef {{ id }} \
author {{ __typename login avatarUrl ... on User {{ name }} }} \
autoMergeRequest {{ mergeMethod }} \
mergeQueueRemovals: timelineItems(last: 1, itemTypes: [REMOVED_FROM_MERGE_QUEUE_EVENT]) \
@include(if: $mergeQueue) {{ nodes {{ ... on RemovedFromMergeQueueEvent {{ id createdAt reason }} }} }} \
viewerCanUpdate viewerDidAuthor viewerCanUpdateBranch \
baseRef {{ compare(headRef: $headRef) {{ behindBy }} }} \
reviewRequests(first: $requestedReviewers) {{ nodes {{ requestedReviewer {{ \
... on User {{ login name }} ... on Bot {{ login }} \
... on Team {{ slug combinedSlug teamName: name teamAvatarUrl: avatarUrl }} }} }} }} \
labels(first: 100) {{ nodes {{ name color description }} }} \
commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ \
contexts(first: 100) {{ nodes {{ ...CheckContext }} pageInfo {{ hasNextPage endCursor }} }} \
}} }} }} }} }} }} }} {CHECK_CONTEXT}"
    )
}

/// `query PullRequestCheckContexts`: the head commit's checks, a page at a time.
pub fn pull_request_check_contexts() -> String {
    format!(
        "query PullRequestCheckContexts($owner: String!, $name: String!, $number: Int!, \
$required: Boolean!, $after: String) {{ repository(owner: $owner, name: $name) {{ \
pullRequest(number: $number) {{ state mergedAt headRefOid \
commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ \
contexts(first: 100, after: $after) {{ nodes {{ ...CheckContext }} \
pageInfo {{ hasNextPage endCursor }} }} }} }} }} }} }} }} }} {CHECK_CONTEXT}"
    )
}

/// `query PullRequestPreview`.
pub const PULL_REQUEST_PREVIEW: &str = "query PullRequestPreview($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
number title url state isDraft createdAt updatedAt \
author { __typename login avatarUrl ... on User { name } } } } }";

/// The summary read. The original batches several references into one document; this port sends
/// one per reference with the same selection, and records the batching as a gap.
pub const PULL_REQUEST_SUMMARY: &str = "query PullRequestSummary($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
number title url state isDraft headRefName baseRefName closedAt mergedAt updatedAt \
additions deletions changedFiles reviewDecision mergeable headRefOid \
author { __typename login avatarUrl ... on User { name } } \
autoMergeRequest { mergeMethod } \
commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } } } }";

/// Line counts alone, for `pullRequests.listStats`.
pub const PULL_REQUEST_STATS: &str = "query PullRequestStats($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { additions deletions } } }";

/// The head commit alone, for the review guide's `currentHeadSha`.
pub const PULL_REQUEST_HEAD_SHA: &str = "query PullRequestHeadSha($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { headRefOid } } }";

/// The stack a pull request belongs to, with each layer.
pub const PULL_REQUEST_STACK: &str = "query PullRequestStackRead($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
url stack { id number baseRefName \
pullRequests(first: 50) { nodes { number title isDraft headRefName headRefOid state } } } } } }";

/// `query PullRequestActivity`: the conversation outside the review threads.
pub const PULL_REQUEST_ACTIVITY: &str = "query PullRequestActivity($owner: String!, $name: String!, $number: Int!, \
$head: Boolean!, $withComments: Boolean!, $commentsAfter: String, \
$withReviews: Boolean!, $reviewsAfter: String) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
author @include(if: $head) { __typename login avatarUrl ... on User { name } } \
commits(last: 100) @include(if: $head) { nodes { commit { id oid messageHeadline committedDate \
parents(first: 1) { totalCount } \
authors(first: 10) { nodes { name email user { login } } } } } } \
comments(first: 100, after: $commentsAfter) @include(if: $withComments) { \
pageInfo { hasNextPage endCursor } \
nodes { id body createdAt lastEditedAt url isMinimized \
author { __typename login avatarUrl ... on User { name } } } } \
reviews(first: 100, after: $reviewsAfter) @include(if: $withReviews) { \
pageInfo { hasNextPage endCursor } \
nodes { id body state submittedAt lastEditedAt url isMinimized \
author { __typename login avatarUrl ... on User { name } } } } } } }";

/// `fragment Reactions on Reactable`.
const REACTIONS: &str = "fragment Reactions on Reactable { reactionGroups { content viewerHasReacted \
reactors(first: 10) { totalCount nodes { \
... on User { login } ... on Bot { login } ... on Organization { login } ... on Mannequin { login } } } } }";

/// `fragment ThreadComment on PullRequestReviewComment`.
const THREAD_COMMENT: &str = "fragment ThreadComment on PullRequestReviewComment { \
id author { __typename login avatarUrl } body createdAt lastEditedAt url isMinimized \
pullRequestReview { url } ...Reactions }";

/// `fragment ReviewThreadPage on PullRequestReviewThreadConnection`.
const REVIEW_THREAD_PAGE: &str = "fragment ReviewThreadPage on PullRequestReviewThreadConnection { \
totalCount pageInfo { hasNextPage endCursor } \
nodes { id isResolved isOutdated path line diffSide \
comments(first: 10) { totalCount pageInfo { hasNextPage endCursor } nodes { ...ThreadComment } } } }";

/// `query ReviewThreads`: the first page of threads, the people on the review and the reactions.
pub fn review_threads() -> String {
    format!(
        "query ReviewThreads($owner: String!, $name: String!, $number: Int!, \
$requestedReviewers: Int!) {{ viewer {{ login }} \
repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ \
reviewThreads(first: 100) {{ ...ReviewThreadPage }} \
viewerCanUpdate viewerDidAuthor \
author {{ __typename login avatarUrl }} ...Reactions \
comments(first: 100) {{ nodes {{ id lastEditedAt author {{ __typename login avatarUrl }} ...Reactions }} }} \
reviews(first: 100) {{ nodes {{ id lastEditedAt author {{ __typename login avatarUrl }} ...Reactions }} }} \
reviewRequests(first: $requestedReviewers) {{ nodes {{ requestedReviewer {{ \
... on User {{ login name avatarUrl }} ... on Bot {{ login avatarUrl }} \
... on Team {{ combinedSlug teamName: name teamAvatarUrl: avatarUrl }} }} }} }} \
latestReviews(first: 50) {{ nodes {{ state isMinimized author {{ __typename login avatarUrl }} }} }} \
}} }} }} {REVIEW_THREAD_PAGE} {THREAD_COMMENT} {REACTIONS}"
    )
}

/// `query ReviewThreadPages`: the threads past the first page.
pub fn review_thread_pages() -> String {
    format!(
        "query ReviewThreadPages($owner: String!, $name: String!, $number: Int!, $after: String!) {{ \
viewer {{ login }} repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ \
reviewThreads(first: 100, after: $after) {{ ...ReviewThreadPage }} }} }} }} \
{REVIEW_THREAD_PAGE} {THREAD_COMMENT} {REACTIONS}"
    )
}

/// `query ReviewThreadComments`: the rest of one thread's conversation.
pub fn review_thread_comments() -> String {
    format!(
        "query ReviewThreadComments($owner: String!, $name: String!, $number: Int!, \
$threadId: ID!, $after: String) {{ viewer {{ login }} \
repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ id }} }} \
node(id: $threadId) {{ ... on PullRequestReviewThread {{ pullRequest {{ id }} \
comments(first: 100, after: $after) {{ pageInfo {{ hasNextPage endCursor }} \
nodes {{ ...ThreadComment }} }} }} }} }} {THREAD_COMMENT} {REACTIONS}"
    )
}

/// `query PullRequestFilesViewed`.
pub const PULL_REQUEST_FILES_VIEWED: &str = "query PullRequestFilesViewed($owner: String!, $name: String!, \
$number: Int!, $after: String) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
files(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
nodes { path viewerViewedState } } } } }";

/// `query PullRequestFileStats`.
pub const PULL_REQUEST_FILE_STATS: &str = "query PullRequestFileStats($owner: String!, $name: String!, \
$number: Int!, $after: String) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
changedFiles files(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
nodes { path additions deletions } } } } }";

/// `query ReviewerCandidates`.
pub const REVIEWER_CANDIDATES: &str = "query ReviewerCandidates($owner: String!, $name: String!, \
$number: Int!, $query: String) { repository(owner: $owner, name: $name) { \
assignableUsers(first: 100, query: $query) { pageInfo { hasNextPage } nodes { login name avatarUrl } } \
pullRequest(number: $number) { author { login } \
reviewRequests(first: 100) { nodes { requestedReviewer { \
... on User { login name avatarUrl } \
... on Team { slug combinedSlug teamName: name teamAvatarUrl: avatarUrl } \
... on Bot { login avatarUrl } } } } } } }";

/// `query LabelCandidates`.
pub const LABEL_CANDIDATES: &str = "query LabelCandidates($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { \
labels(first: 100, orderBy: { field: NAME, direction: ASC }) { pageInfo { hasNextPage } \
nodes { name color description } } \
pullRequest(number: $number) { labels(first: 100) { nodes { name } } } } }";

/// `query RepositoryLabels`.
pub const REPOSITORY_LABELS: &str = "query RepositoryLabels($owner: String!, $name: String!, $query: String) { \
repository(owner: $owner, name: $name) { \
labels(first: 100, query: $query, orderBy: { field: NAME, direction: ASC }) { \
pageInfo { hasNextPage } nodes { name color } } } }";

/// `query RepositoryAuthors`.
pub const REPOSITORY_AUTHORS: &str = "query RepositoryAuthors($owner: String!, $name: String!, $query: String) { \
repository(owner: $owner, name: $name) { \
mentionableUsers(first: 50, query: $query) { pageInfo { hasNextPage } nodes { login name avatarUrl } } } }";

/// `fragment ReferenceCandidate on IssueOrPullRequest` with `query RepositoryReferences`.
pub const REPOSITORY_REFERENCES: &str = "query RepositoryReferences($owner: String!, $name: String!, \
$q: String!, $number: Int!, $exact: Boolean!) { \
search(query: $q, type: ISSUE, first: 20) { pageInfo { hasNextPage } nodes { ...ReferenceCandidate } } \
repository(owner: $owner, name: $name) @include(if: $exact) { \
issueOrPullRequest(number: $number) { ...ReferenceCandidate } } } \
fragment ReferenceCandidate on IssueOrPullRequest { __typename \
... on Issue { number title issueState: state } \
... on PullRequest { number title pullRequestState: state } }";

/// The node id of a pull request, which every mutation below takes.
pub const PULL_REQUEST_NODE_ID: &str = "query PullRequestNodeId($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { id } } }";

/// `fragment PullRequestActionSummary on PullRequest`, which every action reads back.
pub const ACTION_SUMMARY: &str = "fragment PullRequestActionSummary on PullRequest { \
number title url headRefName baseRefName state isDraft updatedAt mergedAt closedAt headRefOid \
author { login avatarUrl ... on User { name } } autoMergeRequest { mergeMethod } }";

/// One mutation document with the action summary fragment appended.
pub fn with_summary(body: &str) -> String {
    format!("{body} {ACTION_SUMMARY}")
}

pub const ADD_COMMENT: &str = "mutation AddComment($subjectId: ID!, $body: String!) { \
addComment(input: { subjectId: $subjectId, body: $body }) { clientMutationId } }";

pub const ADD_REVIEW_THREAD_REPLY: &str = "mutation AddReviewThreadReply($threadId: ID!, $body: String!) { \
addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) { comment { id } } }";

pub const ADD_REACTION: &str = "mutation AddReaction($subjectId: ID!, $content: ReactionContent!) { \
addReaction(input: { subjectId: $subjectId, content: $content }) { reaction { content } } }";

pub const REMOVE_REACTION: &str = "mutation RemoveReaction($subjectId: ID!, $content: ReactionContent!) { \
removeReaction(input: { subjectId: $subjectId, content: $content }) { reaction { content } } }";

pub const RESOLVE_REVIEW_THREAD: &str = "mutation ResolveReviewThread($threadId: ID!) { \
resolveReviewThread(input: { threadId: $threadId }) { thread { isResolved } } }";

pub const UNRESOLVE_REVIEW_THREAD: &str = "mutation UnresolveReviewThread($threadId: ID!) { \
unresolveReviewThread(input: { threadId: $threadId }) { thread { isResolved } } }";

pub const UPDATE_PULL_REQUEST: &str = "mutation UpdatePullRequest($pullRequestId: ID!, $title: String, \
$body: String, $maintainerCanModify: Boolean) { \
updatePullRequest(input: { pullRequestId: $pullRequestId, title: $title, body: $body, \
maintainerCanModify: $maintainerCanModify }) { pullRequest { id } } }";

pub const UPDATE_ISSUE_COMMENT: &str = "mutation UpdateIssueComment($commentId: ID!, $body: String!) { \
updateIssueComment(input: { id: $commentId, body: $body }) { issueComment { id } } }";

pub const UPDATE_REVIEW_COMMENT: &str = "mutation UpdateReviewComment($commentId: ID!, $body: String!) { \
updatePullRequestReviewComment(input: { pullRequestReviewCommentId: $commentId, body: $body }) { \
pullRequestReviewComment { id } } }";

pub const SET_FILE_VIEWED: &str = "mutation SetFileViewed($pullRequestId: ID!, $path: String!, $viewed: Boolean!) { \
markFileAsViewed(input: { pullRequestId: $pullRequestId, path: $path }) @include(if: $viewed) { clientMutationId } \
unmarkFileAsViewed(input: { pullRequestId: $pullRequestId, path: $path }) @skip(if: $viewed) { clientMutationId } }";

pub const MERGE_PULL_REQUEST: &str = "mutation MergePullRequest($input: MergePullRequestInput!) { \
mergePullRequest(input: $input) { pullRequest { ...PullRequestActionSummary } } }";

pub const ENABLE_AUTO_MERGE: &str = "mutation EnablePullRequestAutoMerge($input: EnablePullRequestAutoMergeInput!) { \
enablePullRequestAutoMerge(input: $input) { pullRequest { ...PullRequestActionSummary } } }";

pub const DISABLE_AUTO_MERGE: &str = "mutation DisablePullRequestAutoMerge($pullRequestId: ID!) { \
disablePullRequestAutoMerge(input: { pullRequestId: $pullRequestId }) { \
pullRequest { ...PullRequestActionSummary } } }";

/// Its own document: Enterprise Server rejects `includeStack` wherever it is named.
pub const DISABLE_STACK_AUTO_MERGE: &str = "mutation DisableStackAutoMerge($pullRequestId: ID!) { \
disablePullRequestAutoMerge(input: { pullRequestId: $pullRequestId, includeStack: true }) { \
pullRequest { ...PullRequestActionSummary } } }";

pub const UPDATE_PULL_REQUEST_BRANCH: &str = "mutation UpdatePullRequestBranch($pullRequestId: ID!, \
$expectedHeadOid: GitObjectID!, $updateMethod: PullRequestBranchUpdateMethod!) { \
updatePullRequestBranch(input: { pullRequestId: $pullRequestId, expectedHeadOid: $expectedHeadOid, \
updateMethod: $updateMethod }) { pullRequest { ...PullRequestActionSummary } } }";

pub const MARK_READY_FOR_REVIEW: &str = "mutation MarkPullRequestReadyForReview($pullRequestId: ID!) { \
markPullRequestReadyForReview(input: { pullRequestId: $pullRequestId }) { \
pullRequest { ...PullRequestActionSummary } } }";

pub const CONVERT_TO_DRAFT: &str = "mutation ConvertPullRequestToDraft($pullRequestId: ID!) { \
convertPullRequestToDraft(input: { pullRequestId: $pullRequestId }) { \
pullRequest { ...PullRequestActionSummary } } }";

pub const CLOSE_PULL_REQUEST: &str = "mutation ClosePullRequest($pullRequestId: ID!) { \
closePullRequest(input: { pullRequestId: $pullRequestId }) { pullRequest { ...PullRequestActionSummary } } }";

pub const REOPEN_PULL_REQUEST: &str = "mutation ReopenPullRequest($pullRequestId: ID!) { \
reopenPullRequest(input: { pullRequestId: $pullRequestId }) { pullRequest { ...PullRequestActionSummary } } }";

pub const REVERT_PULL_REQUEST: &str = "mutation RevertPullRequest($pullRequestId: ID!) { \
revertPullRequest(input: { pullRequestId: $pullRequestId }) { revertPullRequest { id } } }";

pub const DELETE_PULL_REQUEST_BRANCH: &str = "mutation DeletePullRequestBranch($input: UpdateRefsInput!) { \
updateRefs(input: $input) { clientMutationId } }";

/// The pull request fields every `git.*` read selects.
const PULL_REQUEST_NODE: &str = "fragment PullRequestNode on PullRequest { \
number title url baseRefName headRefName headRefOid state isDraft mergedAt closedAt updatedAt \
isCrossRepository headRepository { name nameWithOwner } headRepositoryOwner { login } }";

/// One pull request by its number, as `git.resolvePullRequest` reads it.
pub fn pull_request_by_number() -> String {
    format!(
        "query PullRequestByNumber($owner: String!, $name: String!, $number: Int!) {{ \
repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ ...PullRequestNode }} }} }} \
{PULL_REQUEST_NODE}"
    )
}

/// The pull requests on one head branch. `gh pr list` orders the same way, so a head with more
/// matches than the limit keeps the same rows.
pub fn pull_requests_by_head() -> String {
    format!(
        "query PullRequestsByHead($owner: String!, $name: String!, $head: String!, \
$states: [PullRequestState!], $first: Int!) {{ repository(owner: $owner, name: $name) {{ \
pullRequests(headRefName: $head, states: $states, first: $first, \
orderBy: {{ field: CREATED_AT, direction: DESC }}) {{ nodes {{ ...PullRequestNode }} }} }} }} \
{PULL_REQUEST_NODE}"
    )
}

/// Whether a comment, review or thread id belongs to this pull request, so an id from elsewhere
/// cannot be written through it. An issue comment's pull request is nullable, the other three are
/// not, so each is aliased apart.
pub const PULL_REQUEST_SUBJECT: &str = "query PullRequestSubject($owner: String!, $name: String!, \
$number: Int!, $subjectId: ID!) { repository(owner: $owner, name: $name) { \
pullRequest(number: $number) { id } } \
node(id: $subjectId) { __typename id \
... on IssueComment { pullRequest { id } } \
... on PullRequestReviewComment { reviewCommentPullRequest: pullRequest { id } } \
... on PullRequestReview { reviewPullRequest: pullRequest { id } } \
... on PullRequestReviewThread { threadPullRequest: pullRequest { id } } } }";

/// The branch a merged or closed pull request still has, and the repository it lives in.
pub const BRANCH_TO_DELETE: &str = "query PullRequestBranchToDelete($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
state headRefName baseRefName headRefOid headRepository { id } } } }";

/// The source branch as its own repository holds it now, beside that repository's default branch,
/// so a branch that moved on or is the default is never deleted.
pub const SOURCE_BRANCH: &str = "query PullRequestSourceBranch($repositoryId: ID!, $ref: String!) { \
node(id: $repositoryId) { __typename ... on Repository { defaultBranchRef { name } \
ref(qualifiedName: $ref) { target { oid } } } } }";

/// What `gh pr merge` and `gh pr update-branch` read before they act.
pub const ACTION_STATE: &str = "query PullRequestActionState($owner: String!, $name: String!, \
$number: Int!, $headRef: String!) { repository(owner: $owner, name: $name) { \
pullRequest(number: $number) { id headRefOid isMergeQueueEnabled mergeStateStatus \
baseRef { compare(headRef: $headRef) { behindBy } } } } }";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listing_search_carries_the_row_fragment() {
        let document = pull_request_search();
        assert!(document.contains("fragment PullRequestRow on PullRequest"));
        assert!(document.contains("...PullRequestRow"));
    }

    #[test]
    fn the_core_read_carries_the_check_context_fragment() {
        let document = pull_request_core();
        assert!(document.contains("fragment CheckContext on StatusCheckRollupContext"));
        assert!(document.contains("...CheckContext"));
    }

    #[test]
    fn the_thread_reads_carry_every_fragment_they_name() {
        for document in [
            review_threads(),
            review_thread_pages(),
            review_thread_comments(),
        ] {
            for fragment in ["ThreadComment", "Reactions"] {
                assert!(
                    document.contains(&format!("fragment {fragment} on")),
                    "{fragment}"
                );
                assert!(document.contains(&format!("...{fragment}")), "{fragment}");
            }
        }
    }

    #[test]
    fn every_action_mutation_can_be_sent_with_its_summary_fragment() {
        let document = with_summary(MERGE_PULL_REQUEST);
        assert!(document.contains("fragment PullRequestActionSummary on PullRequest"));
    }
}
