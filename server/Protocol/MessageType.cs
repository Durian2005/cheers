namespace Peerline.Server.Protocol;

/// <summary>
/// 帧头 <c>type</c> 字段的取值，与 <c>docs/protocol.md</c> §3 / §4 的消息表逐条对应。
/// </summary>
/// <remarks>
/// 编号是线上协议的一部分，**不允许重排或复用**；新增消息只能占用未使用编号（§6）。
/// <see cref="FileChunk"/> 的负载是二进制而不是 JSON，因此不进 <see cref="MessageCodec"/> 的 JSON 分派。
/// </remarks>
public enum MessageType : byte
{
    /// <summary>1 · 登录请求（C→S）。</summary>
    Login = 1,

    /// <summary>2 · 登录成功（S→C）。</summary>
    LoginOk = 2,

    /// <summary>3 · 登录失败（S→C）。</summary>
    LoginErr = 3,

    /// <summary>4 · 注册请求（C→S）。</summary>
    Register = 4,

    /// <summary>5 · 注册结果（S→C）。</summary>
    RegisterResult = 5,

    /// <summary>6 · 上报 P2P 监听端点（C→S）。</summary>
    Endpoint = 6,

    /// <summary>7 · 请求好友列表（C→S）。</summary>
    FriendListReq = 7,

    /// <summary>8 · 好友列表响应（S→C）。</summary>
    FriendList = 8,

    /// <summary>9 · 搜索用户（C→S）。</summary>
    FriendSearch = 9,

    /// <summary>10 · 搜索结果（S→C）。</summary>
    FriendSearchResult = 10,

    /// <summary>11 · 发送好友申请（C→S）。</summary>
    FriendAdd = 11,

    /// <summary>12 · 收到好友申请（S→C）。</summary>
    FriendReq = 12,

    /// <summary>13 · 同意好友申请（C→S）。</summary>
    FriendAccept = 13,

    /// <summary>14 · 好友关系已建立（S→C）。</summary>
    FriendAdded = 14,

    /// <summary>15 · 在线状态变化（S→C）。</summary>
    Presence = 15,

    /// <summary>16 · 查询对端直连端点（C→S）。</summary>
    PeerQuery = 16,

    /// <summary>17 · 对端端点响应（S→C）。</summary>
    PeerEndpoint = 17,

    /// <summary>18 · 心跳（C→S）。</summary>
    Ping = 18,

    /// <summary>19 · 心跳应答（S→C）。</summary>
    Pong = 19,

    // 50–59：P2P 被动方身份反查段（协议 §3.2）。目前占用 50/51，其余留作扩展。

    /// <summary>50 · 按证书指纹反查归属（C→S）。</summary>
    PeerIdentifyReq = 50,

    /// <summary>51 · 指纹归属结果（S→C）。</summary>
    PeerIdentify = 51,

    // 60–69：好友域扩展段（协议 §3.1）。1–19 已连续占满，20–49 是 P2P，
    // 50–59 已被身份反查占用，因此好友域从 60 起。

    /// <summary>60 · 请求待处理好友申请列表（C→S）。</summary>
    FriendPendingReq = 60,

    /// <summary>61 · 待处理好友申请列表（S→C）。</summary>
    FriendPending = 61,

    /// <summary>62 · 好友申请结果（S→C）。</summary>
    FriendAddResult = 62,

    /// <summary>63 · 同意好友申请的结果（S→C）。</summary>
    FriendAcceptResult = 63,

    /// <summary>64 · 拒绝好友申请（C→S）。</summary>
    FriendReject = 64,

    /// <summary>65 · 拒绝好友申请的结果（S→C）。</summary>
    FriendRejectResult = 65,

    /// <summary>66 · 好友资料变更推送（S→C）。</summary>
    FriendProfile = 66,

    // 70–79：账号扩展段（协议 §3.3）。资料更新属于账号域，与好友域分开编号；
    // 1–19 已满，只能另开一段。

    /// <summary>70 · 更新个人资料（C→S）。</summary>
    ProfileUpdate = 70,

    /// <summary>71 · 资料更新结果（S→C）。</summary>
    ProfileUpdated = 71,

    /// <summary>72 · 申请账号编号（C→S）。注册前必须取号，见协议 §3.3。</summary>
    AllocAccount = 72,

    /// <summary>73 · 账号编号分配结果（S→C）。</summary>
    AllocAccountOk = 73,

    /// <summary>74 · 修改密码（C→S）。要求已登录，不在守卫白名单里。</summary>
    ChangePassword = 74,

    /// <summary>75 · 修改密码结果（S→C）。成功后该用户的 token 已作废。</summary>
    ChangePasswordResult = 75,

    /// <summary>20 · 建连后声明身份（P2P）。</summary>
    Hello = 20,

    /// <summary>21 · 文本消息（P2P）。</summary>
    Text = 21,

    /// <summary>22 · 送达回执（P2P）。</summary>
    Ack = 22,

    /// <summary>23 · 正在输入（P2P）。</summary>
    Typing = 23,

    /// <summary>24 · 已读回执（P2P）。</summary>
    Read = 24,

    /// <summary>25 · P2P 心跳探测（P2P，空负载，协议 §4.6）。</summary>
    P2pPing = 25,

    /// <summary>26 · P2P 心跳应答（P2P，空负载，协议 §4.6）。</summary>
    P2pPong = 26,

    /// <summary>30 · 文件提议（P2P）。</summary>
    FileOffer = 30,

    /// <summary>31 · 同意接收（P2P）。</summary>
    FileAccept = 31,

    /// <summary>32 · 拒绝接收（P2P）。</summary>
    FileReject = 32,

    /// <summary>33 · 文件块（P2P，二进制负载，不走 JSON）。</summary>
    FileChunk = 33,

    /// <summary>34 · 文件传输完成（P2P）。</summary>
    FileDone = 34,

    /// <summary>35 · 文件通道错误（P2P）。</summary>
    FileError = 35,

    /// <summary>39 · 关闭会话（P2P）。</summary>
    Bye = 39,
}
